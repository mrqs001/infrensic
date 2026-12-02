// A state's own shape, so that it is never told by colour alone: a disc for fine, a triangle for
// slow, a diamond for failing, and an open ring for unknown. Drawn with presentation attributes
// only, which the server's policy allows where it refuses a style attribute. The state's word
// goes beside it in text; the icon itself is hidden from a screen reader.

import type { State } from "../dash/figures";
import { STATE } from "../dash/palette";

export function StateIcon({ state, size = 12 }: { state: State; size?: number }) {
  return (
    <svg className="state-icon" data-state={state} width={size} height={size} viewBox="0 0 12 12" aria-hidden="true" focusable="false">
      {state === "fine" && <circle cx="6" cy="6" r="4.5" fill={STATE.fine} />}
      {state === "slow" && <path d="M6 1.2 L11.2 10.4 H0.8 Z" fill={STATE.slow} />}
      {state === "failing" && <rect x="2.4" y="2.4" width="7.2" height="7.2" rx="0.8" fill={STATE.failing} transform="rotate(45 6 6)" />}
      {state === "unknown" && <circle cx="6" cy="6" r="3.75" fill="none" stroke={STATE.unknown} strokeWidth="1.5" />}
    </svg>
  );
}
