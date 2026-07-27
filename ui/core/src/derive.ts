/**
 * Everything computed from telemetry before anything renders it.
 *
 * Kept out of the components because both shells need the same answers and
 * because none of it needs a DOM to test.
 */

import type { LinkQuality, Telemetry } from "./types.js";

/**
 * One bar of the interval distribution.
 *
 * The distribution is worth drawing rather than reducing to two percentiles
 * because the real link is bimodal: about half the intervals are under 100 us
 * — the inside of a burst, since Bluetooth delivers reports in pairs — and the
 * rest are the 1.5 to 4 ms gaps between bursts. A p50 alone describes neither.
 */
export interface Bar {
  /** Inclusive lower bound in nanoseconds. */
  fromNs: number;
  /** Exclusive upper bound, or null for the unbounded top bucket. */
  toNs: number | null;
  count: number;
  /** 0 to 1, of the whole window. */
  share: number;
}

export function distribution(telemetry: Telemetry): Bar[] {
  const total = telemetry.interval_counts.reduce((sum, count) => sum + count, 0);
  const bars: Bar[] = [];
  let from = 0;
  for (let index = 0; index < telemetry.interval_counts.length; index += 1) {
    const to = telemetry.interval_edges_ns[index] ?? null;
    const count = telemetry.interval_counts[index] ?? 0;
    bars.push({ fromNs: from, toNs: to, count, share: total > 0 ? count / total : 0 });
    if (to !== null) from = to;
  }
  return bars;
}

/**
 * Smoothing for numbers that update ten times a second.
 *
 * A rate flickering between 631 and 648 reads as instability that is not there,
 * so displayed values are eased toward the truth. The unsmoothed number stays
 * available for diagnostics, because a bug report wants the real one.
 *
 * Deliberately not a moving average over a fixed count: the daemon already
 * averages over a one-second window, and stacking a second window of unknown
 * length on top would make the number lag in a way nobody could reason about.
 */
export class Smoothed {
  private value: number | null = null;

  constructor(private readonly weight = 0.25) {}

  push(next: number): number {
    if (!Number.isFinite(next)) return this.value ?? 0;
    // The first sample is taken as-is: easing up from zero would show a rate
    // climbing for a second every time a panel opens.
    this.value =
      this.value === null ? next : this.value + (next - this.value) * this.weight;
    return this.value;
  }

  get current(): number {
    return this.value ?? 0;
  }

  reset(): void {
    this.value = null;
  }
}

/**
 * Where a link sits on a four-step scale, for a bar or a colour.
 *
 * The daemon decides `good`/`fair`/`poor` so both shells agree; this only turns
 * that into something a bar can be drawn from.
 */
export function linkStrength(quality: LinkQuality): number {
  switch (quality) {
    case "good":
      return 1;
    case "fair":
      return 0.6;
    case "poor":
      return 0.25;
    default:
      return 0;
  }
}

/** Whether anything is wrong enough to be worth the user's attention. */
export function isDegraded(telemetry: Telemetry): boolean {
  return telemetry.link === "poor" || telemetry.errors > 0;
}

/**
 * The share of reports that arrive inside a burst rather than after a gap.
 *
 * Not a health metric. It is here because a user looking at "650 Hz" and a p50
 * of 50 us deserves an explanation of why those two numbers seem to disagree,
 * and this is the number that explains it.
 */
export function burstShare(telemetry: Telemetry): number {
  const total = telemetry.interval_counts.reduce((sum, count) => sum + count, 0);
  if (total === 0) return 0;
  let inside = 0;
  for (let index = 0; index < telemetry.interval_counts.length; index += 1) {
    const edge = telemetry.interval_edges_ns[index];
    if (edge === undefined || edge > 500_000) break;
    inside += telemetry.interval_counts[index] ?? 0;
  }
  return inside / total;
}
