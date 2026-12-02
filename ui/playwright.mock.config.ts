import { defineConfig } from "@playwright/test";
import base from "./playwright.config";

// The cases whose answers the tests give (tests/mock.ts): no lab server is started or wiped.
export default defineConfig({
  ...base,
  globalSetup: undefined,
  globalTeardown: undefined,
  testMatch: ["chart.spec.ts", "shell.spec.ts", "service.spec.ts", "logs.spec.ts", "map.spec.ts", "hosts.spec.ts", "answers.spec.ts", "libraries.spec.ts", "reading.spec.ts", "look.spec.ts", "projects.spec.ts", "board.spec.ts", "variables.spec.ts", "instruments.spec.ts", "lines.spec.ts", "geo.spec.ts", "gate.spec.ts", "drawing.spec.ts", "editing.spec.ts", "identity.spec.ts", "json.spec.ts", "history.spec.ts", "drafts.spec.ts", "gestures.spec.ts", "rules.spec.ts", "density.spec.ts", "seams.spec.ts", "table.spec.ts", "logs-panel.spec.ts", "trace.spec.ts", "heatmap.spec.ts", "html.spec.ts", "landings.spec.ts", "generating.spec.ts", "scope.spec.ts", "services.spec.ts", "signals.spec.ts", "hosts-ports.spec.ts", "drawer.spec.ts", "done.spec.ts", "panelcases.spec.ts"],
  grepInvert: /on the fixture server/,
});
