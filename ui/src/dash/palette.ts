// Colours for canvas drawings.
// theme.css holds the same values as custom properties; tests/look.spec.ts holds the two alike.
//
// - STATE means state, and nothing else wears it: teal fine, amber slow, rose failing. Each is
//   shown with its own icon and its word (StateIcon), never by colour alone.
// - TRAFFIC is violet, for requests and people, and only where the document asks for it.
// - SERIES is the page's one palette for telling series apart, with a dash for each, in a fixed
//   order: blue, olive, plum, green, sky. Each hue keeps away from the states' and violet's, at
//   least 15 ΔE from each of the four, so that no series reads as a state.
// - PEOPLE_RAMP shades the map by count: one hue, light for more.
//
// This module touches no window when it is read, so a test in Node reads it too.

import { useSyncExternalStore } from "react";
import type { Figure } from "./document";
import type { Reading, State } from "./figures";

export const STATE = { fine: "#3ee0c4", slow: "#ffb84d", failing: "#ff5c8a", unknown: "#6d7a8b" } as const;
export const TRAFFIC = "#a78bfa";
export const SERIES = ["#3b9eff", "#a3e635", "#e879f9", "#22d3ee", "#fb923c"] as const;
/** Each series' own dash, in SERIES' order: solid, dashed, dotted, dash-dot, short dash. */
export const DASHES: readonly (readonly number[] | null)[] = [null, [8, 4], [1, 4], [10, 3, 2, 3], [4, 3]];
export const PEOPLE_RAMP = ["#513f83", "#6851a5", "#8065c9", "#9b7fed", "#b5a0fc"] as const;
/**
 * HEAT_RAMP shades a heatmap's cells by rate: one hue, a steel blue, dark for 0 and light for the
 * answer's largest cell, read linearly between its stops. Its first step clears the panel at 2.2:1,
 * so a measured zero is drawn and never reads as the background, which is no value. It keeps
 * away from the states and violet: along the whole ramp, at least 13.7 ΔE from teal and violet,
 * 20 from amber and 27 from rose.
 */
export const HEAT_RAMP = ["#1f5180", "#176d9b", "#268bb6", "#46abd4", "#96c5fa", "#d4e7fc"] as const;
export const SURFACE = {
  ground: "#080b11",
  glow: "#102033",
  panel: "#10151d",
  raised: "#161f2d",
  rule: "#253347",
  grid: "#1e2a3c",
  track: "#29384f",
  ink: "#e9eef5",
  ink2: "#b3bdc9",
  ink3: "#8b97a6",
  part: "#131e30",
  edge: "#5387bd",
  land: "#1f2b3f",
} as const;

/** What a figure wears: its state's colour, violet, or ink. */
export type Tone = "fine" | "slow" | "failing" | "unknown" | "traffic" | "ink";

/**
 * A figure's tone:
 * - with no value, it is muted, whatever its document asks;
 * - with a threshold, it wears its state: teal, amber and rose appear by a threshold and no other way;
 * - with none and `tone: "traffic"`, it is violet;
 * - with none, it is in ink.
 */
export function toneOf(reading: Reading, figure: Figure): Tone {
  if (reading.value === null) return "unknown";
  if (typeof figure.slow_above === "number" || typeof figure.failing_above === "number") return reading.state;
  return figure.tone === "traffic" ? "traffic" : "ink";
}

/** A tone's colour. A figure with no value is written in the muted ink: the unknown grey marks and fills, and never writes. */
export const TONE: Record<Tone, string> = { fine: STATE.fine, slow: STATE.slow, failing: STATE.failing, unknown: SURFACE.ink3, traffic: TRAFFIC, ink: SURFACE.ink };

/** A state's word, said beside its icon wherever a value is. */
export const WORD: Record<State, string> = { fine: "fine", slow: "slow", failing: "failing", unknown: "unknown" };

const REDUCED = "(prefers-reduced-motion: reduce)";

function watchMotion(changed: () => void): () => void {
  const query = window.matchMedia(REDUCED);
  query.addEventListener("change", changed);
  return () => query.removeEventListener("change", changed);
}

/** Whether the reader asked for less motion. It follows the preference while the page is open, with no reload. */
export function useReducedMotion(): boolean {
  return useSyncExternalStore(
    watchMotion,
    () => window.matchMedia(REDUCED).matches,
    () => false,
  );
}
