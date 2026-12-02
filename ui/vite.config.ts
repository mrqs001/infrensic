import { defineConfig } from "vite";
import react from "@vitejs/plugin-react";
import { buildNamePlugin } from "./scripts/build-name.mjs";

// The page is served by infr-server from the API's own address, so every request is same-origin.
// Its root names the commit it was built from: `data-build` (scripts/build-name.mjs).
export default defineConfig({
  plugins: [react(), buildNamePlugin()],
  build: { outDir: "dist", assetsInlineLimit: 0, sourcemap: false },
  server: { port: 7490, proxy: { "/v1": "http://127.0.0.1:7480" } },
});
