// ELK's layout engine runs as a worker, which the server serves as a file of the page.
import { copyFileSync, mkdirSync } from "node:fs";
mkdirSync("public", { recursive: true });
copyFileSync("node_modules/elkjs/lib/elk-worker.min.js", "public/elk-worker.min.js");
