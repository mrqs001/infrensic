import { rmSync } from "node:fs";
import { resolve } from "node:path";
import { FIXTURE } from "./setup";

// The link and the token open the lab server. They are not left behind.
export default function teardown() {
  for (const name of ["link", "api-token"]) rmSync(resolve(FIXTURE, name), { force: true });
}
