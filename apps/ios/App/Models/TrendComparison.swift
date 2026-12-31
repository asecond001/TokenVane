import Foundation

/// Where the two periods of a comparison begin and end.
struct TrendWindows: Equatable, Sendable {
    let currentStartMs: Int64
    let previousStartMs: Int64
    let previousEndMs: Int64
    let preset: TimeRangePreset

    init(
        currentStartMs: Int64,
        previousStartMs: Int64,
        previousEndMs: Int64 = 0,
        preset: TimeRangePreset = .sevenDays
    ) {
        self.currentStartMs = currentStartMs
        self.previousStartMs = previousStartMs
        self.previousEndMs = previousEndMs
        self.preset = preset
    }
}

/// Sums and splits behind the trends page.
enum TrendComparison {
    /// Builds the calendar-aligned previous period filter for presets that have an intuitive baseline.
    /// Returns `nil` for `.all` and `.custom` where an automatic comparison window is ambiguous.
    static func previousPeriodFilter(
        for preset: TimeRangePreset,
        from filter: AnalyticsFilterDTO,
        now: Date = Date(),
        calendar: Calendar = .current
    ) -> AnalyticsFilterDTO? {
        guard !filter.allTime, preset.supportsPreviousComparison else { return nil }

        let nowMs = Int64(now.timeIntervalSince1970 * 1000)
        let effectiveEndMs = max(filter.startMs, min(filter.endMs, nowMs))
        let currentStartDate = Date(timeIntervalSince1970: Double(filter.startMs) / 1000.0)
        let effectiveEndDate = Date(timeIntervalSince1970: Double(effectiveEndMs) / 1000.0)

        let prevStartDate: Date
        let prevEndMs: Int64

        switch preset {
        case .today:
            prevStartDate = calendar.date(byAdding: .day, value: -1, to: currentStartDate)
                ?? currentStartDate.addingTimeInterval(-86_400)
            let rawEndDate = calendar.date(byAdding: .day, value: -1, to: effectiveEndDate)
                ?? effectiveEndDate.addingTimeInterval(-86_400)
            let prevStartMs = Int64(prevStartDate.timeIntervalSince1970 * 1000)
            let rawEndMs = Int64(rawEndDate.timeIntervalSince1970 * 1000)
            prevEndMs = min(filter.startMs - 1, max(prevStartMs, rawEndMs))

        case .sevenDays:
            prevStartDate = calendar.date(byAdding: .day, value: -7, to: currentStartDate)
                ?? currentStartDate.addingTimeInterval(-7 * 86_400)
            let rawEndDate = calendar.date(byAdding: .day, value: -7, to: effectiveEndDate)
                ?? effectiveEndDate.addingTimeInterval(-7 * 86_400)
            let prevStartMs = Int64(prevStartDate.timeIntervalSince1970 * 1000)
            let rawEndMs = Int64(rawEndDate.timeIntervalSince1970 * 1000)
            prevEndMs = min(filter.startMs - 1, max(prevStartMs, rawEndMs))

        case .thirtyDays:
            prevStartDate = calendar.date(byAdding: .day, value: -30, to: currentStartDate)
                ?? currentStartDate.addingTimeInterval(-30 * 86_400)
            let rawEndDate = calendar.date(byAdding: .day, value: -30, to: effectiveEndDate)
                ?? effectiveEndDate.addingTimeInterval(-30 * 86_400)
            let prevStartMs = Int64(prevStartDate.timeIntervalSince1970 * 1000)
            let rawEndMs = Int64(rawEndDate.timeIntervalSince1970 * 1000)
            prevEndMs = min(filter.startMs - 1, max(prevStartMs, rawEndMs))

        case .month:
            prevStartDate = calendar.date(byAdding: .month, value: -1, to: currentStartDate)
                ?? currentStartDate.addingTimeInterval(-30 * 86_400)
            let prevStartMs = Int64(prevStartDate.timeIntervalSince1970 * 1000)
            let daysInPrevMonth = calendar.range(of: .day, in: .month, for: prevStartDate)?.count ?? 28
            let currentDay = calendar.component(.day, from: effectiveEndDate)
            if currentDay > daysInPrevMonth {
                // Past the last calendar day of the previous month (e.g. Mar 29–31 vs Feb): compare against the whole previous month.
                prevEndMs = max(prevStartMs, filter.startMs - 1)
            } else {
                var endComps = calendar.dateComponents([.year, .month], from: prevStartDate)
                let timeComps = calendar.dateComponents([.day, .hour, .minute, .second, .nanosecond], from: effectiveEndDate)
                endComps.day = timeComps.day
                endComps.hour = timeComps.hour
                endComps.minute = timeComps.minute
                endComps.second = timeComps.second
                endComps.nanosecond = timeComps.nanosecond
                let rawEndDate = calendar.date(from: endComps)
                    ?? calendar.date(byAdding: .month, value: -1, to: effectiveEndDate)
                    ?? prevStartDate
                let rawEndMs = Int64(rawEndDate.timeIntervalSince1970 * 1000)
                prevEndMs = min(filter.startMs - 1, max(prevStartMs, rawEndMs))
            }

        case .all, .custom:
            return nil
        }

        let prevStartMs = Int64(prevStartDate.timeIntervalSince1970 * 1000)
        let prevTzOffset = Int32(calendar.timeZone.secondsFromGMT(for: prevStartDate) / 60)
        return AnalyticsFilterDTO(
            startMs: prevStartMs,
            endMs: prevEndMs,
            providerId: filter.providerId,
            deviceId: filter.deviceId,
            tzOffsetMinutes: prevTzOffset,
            allTime: false
        )
    }

    static func referenceLabel(for preset: TimeRangePreset) -> String {
        switch preset {
        case .today: return L10n.tr("delta.vs_yesterday_same_time", default: "较昨日同期")
        case .sevenDays: return L10n.tr("delta.vs_prev_7d", default: "较前 7 日")
        case .thirtyDays: return L10n.tr("delta.vs_prev_30d", default: "较前 30 日")
        case .month: return L10n.tr("delta.vs_last_month_same_time", default: "较上月同期")
        case .all, .custom: return L10n.tr("delta.vs_previous", default: "较上期")
        }
    }

    static func legendLabel(for windows: TrendWindows, calendar: Calendar = .current) -> String {
        let title: String
        switch windows.preset {
        case .today: title = L10n.tr("trends.prev.yesterday", default: "昨日同期")
        case .sevenDays: title = L10n.tr("trends.prev.7d", default: "前 7 日")
        case .thirtyDays: title = L10n.tr("trends.prev.30d", default: "前 30 日")
        case .month: title = L10n.tr("trends.prev.last_month", default: "上月同期")
        case .all, .custom: title = L10n.tr("trends.prev_period", default: "上期")
        }
        guard windows.previousEndMs >= windows.previousStartMs, windows.previousEndMs > 0 else {
            return title
        }
        let startDate = Date(timeIntervalSince1970: Double(windows.previousStartMs) / 1000.0)
        let endDate = Date(timeIntervalSince1970: Double(windows.previousEndMs) / 1000.0)
        let s = calendar.dateComponents([.month, .day], from: startDate)
        let e = calendar.dateComponents([.month, .day], from: endDate)
        guard let sm = s.month, let sd = s.day, let em = e.month, let ed = e.day else {
            return title
        }
        let span = (sm == em && sd == ed) ? "\(sm)/\(sd)" : "\(sm)/\(sd)–\(em)/\(ed)"
        return "\(title) · \(span)"
    }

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
