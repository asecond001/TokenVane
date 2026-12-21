import Foundation

/// Where the two periods of a comparison begin.
struct TrendWindows: Equatable, Sendable {
    let currentStartMs: Int64
    let previousStartMs: Int64
}

/// Sums and splits behind the trends page.
enum TrendComparison {
    /// Current and previous totals. Without a focused series the previous total covers everything that was used then,
    /// including providers or models that have gone quiet since.
    static func totals(
        _ metric: TrendMetricMode, current: TrendsReportDTO, previous: TrendsReportDTO, key: String?
    ) -> (current: Int64, previous: Int64)? {
        func sum(_ report: TrendsReportDTO) -> Int64 {
            report.comparisons.filter { key == nil || $0.key == key }.reduce(0) { total, row in
                switch metric {
                case .tokens: total + row.currentTokens
                case .cost: total + row.currentCostMicroUsd
                case .requests: total + row.requests
                case .cacheHit: total
                }
            }
        }
        return metric == .cacheHit ? nil : (sum(current), sum(previous))
    }

    static func change(
        _ metric: TrendMetricMode, current: TrendsReportDTO?, previous: TrendsReportDTO?, key: String?
    ) -> Double? {
        guard let current, let previous, let totals = totals(metric, current: current, previous: previous, key: key),
              totals.previous > 0 else { return nil }
        return (Double(totals.current) / Double(totals.previous) - 1) * 100
    }

    /// Pairs every bucket of the previous period with the time it takes up in the current one, counted from where each
    /// period begins. Long ranges leave empty buckets out, so a position in the list says nothing about time.
    static func aligned(
        current: [Int64], previous: [Int64], windows: TrendWindows, stepMs: Int64
    ) -> [(previousMs: Int64, currentMs: Int64)] {
        guard stepMs > 0, let first = current.first, let last = current.last, let previousFirst = previous.first else { return [] }
        /// The first bucket of a period starts at or up to one step before the period itself.
        func firstBucket(_ bucket: Int64, _ startMs: Int64) -> Int64 {
            let steps = (Double(bucket - startMs) / Double(stepMs)).rounded(.up)
            return bucket - Int64(steps) * stepMs
        }
        let shift = firstBucket(first, windows.currentStartMs) - firstBucket(previousFirst, windows.previousStartMs)
        return previous.compactMap { bucket in
            let shifted = bucket + shift
            return shifted >= first && shifted <= last ? (bucket, shifted) : nil
        }
    }

    /// Runs of consecutive buckets that have a hit rate. Buckets without tokens have none, so a line must stop there.
    /// Long ranges leave empty buckets out altogether; a jump of more than one step is a gap as well.
    static func hitRateRuns(_ points: [TrendPointDTO], stepMs: Int64) -> [[TrendPointDTO]] {
        var runs: [[TrendPointDTO]] = []
        var last: Int64?
        for point in points where point.tokens > 0 {
            // Half a step of tolerance: a day lasts 25 hours when the clocks go back.
            if let last, point.bucketStartMs - last <= stepMs + stepMs / 2 {
                runs[runs.count - 1].append(point)
            } else {
                runs.append([point])
            }
            last = point.bucketStartMs
        }
        return runs
    }
}
