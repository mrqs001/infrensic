// ELK, the page's one layout engine: it runs in a worker, off the page's thread, as the classic
// script ELK's engine was compiled for. The worker is made at the first layout asked, by the map
// or by the living drawing's "Arrange", and is the same for both.

import ELK from "elkjs/lib/elk-api.js";
import type { ElkNode } from "elkjs/lib/elk-api";

let made: InstanceType<typeof ELK> | null = null;

export const elk = {
  layout(graph: ElkNode): Promise<ElkNode> {
    made ??= new ELK({ workerUrl: "/elk-worker.min.js" });
    return made.layout(graph);
  },
};
