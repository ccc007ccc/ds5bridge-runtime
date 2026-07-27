/**
 * Turning numbers into text, once, so both shells say the same thing.
 *
 * Formatting lives here rather than in components because "1.5 ms" versus
 * "1500 us" is the kind of difference that quietly appears between two front
 * ends and then never gets reconciled. Every string goes through `t`, so that
 * applies to the translations too.
 */

import { t } from "./i18n.js";
import type { BridgeState, LinkQuality, Status } from "./types.js";

/**
 * A duration, at the precision the measurement actually has.
 *
 * `null` means the sample was past the last histogram bucket, so no bounded
 * answer exists. It is rendered as "over" rather than as a made-up large number.
 */
export function duration(nanos: number | null | undefined): string {
  if (nanos === null || nanos === undefined) return t("value.over");
  if (nanos >= 1_000_000)
    return t("value.milliseconds", { value: (nanos / 1e6).toFixed(2) });
  if (nanos >= 1_000)
    return t("value.microseconds", { value: Math.round(nanos / 1e3) });
  return t("value.nanoseconds", { value: nanos });
}

/**
 * A percentile, marked as the bucket bound it is.
 *
 * The daemon reports the upper edge of the bucket a percentile falls in, not an
 * interpolation, so writing "1.50 ms" flat would claim precision the data does
 * not have.
 */
export function percentile(nanos: number | null | undefined): string {
  return nanos === null || nanos === undefined
    ? t("value.over")
    : t("value.atMost", { value: duration(nanos) });
}

export function rate(hz: number): string {
  return t("value.hz", { value: Math.round(hz) });
}

/**
 * The rate exactly as measured.
 *
 * `rate` rounds, because a display flickering between 637 and 641 reads as
 * instability that is not there. Diagnostics is the one place that wants the
 * number a bug report can be reasoned about, so it does not round.
 */
export function rateExact(hz: number): string {
  return t("value.hz", { value: hz.toFixed(1) });
}

export function perSecond(value: number, digits = 1): string {
  return t("value.perSecond", { value: value.toFixed(digits) });
}

export function uptime(ms: number | undefined): string {
  if (ms === undefined) return "";
  const seconds = Math.floor(ms / 1000);
  if (seconds < 60) return t("value.seconds", { value: seconds });
  const minutes = Math.floor(seconds / 60);
  if (minutes < 60)
    return t("value.minutesSeconds", { minutes, seconds: seconds % 60 });
  const hours = Math.floor(minutes / 60);
  return t("value.hoursMinutes", { hours, minutes: minutes % 60 });
}

export function percent(fraction: number): string {
  return `${Math.round(fraction * 100)}%`;
}

/** A short label for the state. */
export function stateLabel(state: BridgeState): string {
  return t(`state.label.${state}`);
}

/**
 * What the user should actually do, which is not the same as what the state is.
 *
 * `blocked` is the reason this function exists. The access module refuses to act
 * on a system that grants controller access by group membership, and a switch
 * that silently does nothing is worse than no switch, so the UI has to say what
 * happened and why.
 *
 * The daemon's own `reason` is passed through untranslated: it names a group or
 * a path that exists on the machine, and translating it would be inventing a
 * different fact.
 */
export function stateAdvice(status: Status): string {
  if (status.state === "blocked" && status.reason) return status.reason;
  return t(`state.advice.${status.state}`);
}

export function linkLabel(link: LinkQuality): string {
  return t(`link.${link}`);
}

/** Explains a rate and a sub-millisecond p50 seeming to disagree. */
export function burstExplanation(share: number): string {
  if (share < 0.1) return t("burst.even");
  return t("burst.paired", { percent: percent(share) });
}
