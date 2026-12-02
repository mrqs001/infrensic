import { execFileSync } from "node:child_process";
import { resolve } from "node:path";

export const FIXTURE = resolve(import.meta.dirname, "../../target/ui-fixture");

export default function setup() {
  execFileSync(resolve(import.meta.dirname, "serve-fixture.sh"), [FIXTURE], { stdio: "inherit" });
}
