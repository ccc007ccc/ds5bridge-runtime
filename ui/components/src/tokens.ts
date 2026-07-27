/**
 * The only styling difference permitted between the two shells.
 *
 * Steam supplies its own theme and a plugin that hardcodes colours fights it,
 * so components take every colour from here and each shell supplies the set.
 * Keeping the set this small is the point: a component that needs a token that
 * does not exist is a component making a host assumption.
 */
export interface Tokens {
  text: string;
  textDim: string;
  surface: string;
  surfaceRaised: string;
  border: string;
  accent: string;
  good: string;
  fair: string;
  poor: string;
  /** Base size in px; both shells use the same scale from it. */
  fontSize: number;
  radius: number;
  gap: number;
}

/**
 * A dark set that reads acceptably on its own.
 *
 * Not "the Decky theme" or "the desktop theme": it is the fallback for a shell
 * that has not supplied one, so a component rendered in a test or a new host
 * still looks like something.
 */
export const defaultTokens: Tokens = {
  text: "#e8e8ea",
  textDim: "#9a9aa3",
  surface: "#1a1a1f",
  surfaceRaised: "#24242b",
  border: "#33333d",
  accent: "#4a9eff",
  good: "#3fbf6f",
  fair: "#e0b040",
  poor: "#e05a4a",
  fontSize: 13,
  radius: 6,
  gap: 8,
};

export function qualityColour(
  tokens: Tokens,
  quality: "good" | "fair" | "poor" | "unknown",
): string {
  switch (quality) {
    case "good":
      return tokens.good;
    case "fair":
      return tokens.fair;
    case "poor":
      return tokens.poor;
    default:
      return tokens.textDim;
  }
}
