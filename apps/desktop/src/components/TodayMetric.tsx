import { AnimatedNumber } from './AnimatedNumber';
import { formatCost, formatExactInt, formatTokens } from '../lib/format';
import type { CurrencyCode } from '../types/ipc';

/**
 * Today's figures. Every view shows them through these components, so they look the same and count
 * up the same way. Until the first value arrives they show a dash instead of counting up from zero.
 */
interface TodayMetricProps {
  value: number | null | undefined;
}

function TodayMetric({ value, formatter }: TodayMetricProps & { formatter: (n: number) => string }) {
  if (value === null || value === undefined) return <span>—</span>;
  return <AnimatedNumber value={value} formatter={formatter} />;
}

export function TodayTokens({ value }: TodayMetricProps) {
  return <TodayMetric value={value} formatter={formatTokens} />;
}

export function TodayCost({
  value,
  currency,
  rate,
}: TodayMetricProps & { currency: CurrencyCode; rate: string }) {
  return <TodayMetric value={value} formatter={(microUsd) => formatCost(microUsd, currency, rate)} />;
}

export function TodayRequests({ value }: TodayMetricProps) {
  return <TodayMetric value={value} formatter={formatExactInt} />;
}
