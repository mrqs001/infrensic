// The panel types of infrensic.dashboard/1, in the order "+ Panel" lists them. Adding a type is
// adding its module and listing it here: the board knows no type by name (dash/registry.ts).

import type { PanelType } from "../dash/registry";
import { bars } from "./bars";
import { geo } from "./geo";
import { healthType } from "./health";
import { heatmap } from "./heatmap";
import { html } from "./html";
import { livingDrawing } from "./living-drawing";
import { logs } from "./logs";
import { ring } from "./ring";
import { stat } from "./stat";
import { table } from "./table";
import { timeseries } from "./timeseries";
import { trace } from "./trace";

export const TYPES: readonly PanelType[] = [livingDrawing, stat, ring, healthType, timeseries, bars, table, logs, trace, geo, heatmap, html];
