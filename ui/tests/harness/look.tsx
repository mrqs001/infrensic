// The look's moving parts, for tests/look.spec.ts: a probe that says what useReducedMotion gives
// now, the four state icons, and the palette Explore's chart draws with beside the page's one.
// Built for the tests alone: the page's own bundle does not hold it.

import { createRoot } from "react-dom/client";
import "../../src/theme.css";
import "../../src/styles.css";
import { StateIcon } from "../../src/board/StateIcon";
import { DASHES as CHART_DASHES, SERIES as CHART_SERIES } from "../../src/Chart";
import { SERIES, useReducedMotion } from "../../src/dash/palette";

function Probe() {
  const reduced = useReducedMotion();
  return (
    <>
      <output id="motion">{reduced ? "still" : "moving"}</output>
      <p id="icons">
        <StateIcon state="fine" />
        <StateIcon state="slow" />
        <StateIcon state="failing" />
        <StateIcon state="unknown" />
      </p>
    </>
  );
}

declare global {
  interface Window {
    look: { chart: { series: string[]; dashes: (string | null)[]; same: boolean } };
  }
}

window.look = { chart: { series: [...CHART_SERIES], dashes: CHART_DASHES.map((d) => d ?? null), same: (CHART_SERIES as readonly string[]) === SERIES } };
createRoot(document.getElementById("root")!).render(<Probe />);
document.body.dataset.ready = "look";
