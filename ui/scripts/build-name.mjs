// The name of a build of the page: the commit it is built from, `git rev-parse HEAD`, with "+"
// when the tree has changes not committed (`git status --porcelain` says anything), and "unknown"
// outside a git checkout. The page's root carries it as `data-build`, so
// a gate can tell the page it serves is the one it built.
// usage: node scripts/build-name.mjs   (prints the name a build made now would carry)
import { execFileSync } from "node:child_process";
import { dirname } from "node:path";
import { fileURLToPath } from "node:url";

const HERE = dirname(fileURLToPath(import.meta.url));

export function buildName() {
  try {
    const git = (...args) => execFileSync("git", args, { cwd: HERE, encoding: "utf8", stdio: ["ignore", "pipe", "ignore"] });
    const commit = git("rev-parse", "HEAD").trim();
    return git("status", "--porcelain").trim() === "" ? commit : `${commit}+`;
  } catch {
    return "unknown";
  }
}

/** A Vite plugin that writes the build's name into index.html's `data-build="%BUILD%"`. */
export function buildNamePlugin() {
  let name = null;
  return {
    name: "infrensic-build-name",
    transformIndexHtml(html) {
      name ??= buildName();
      return html.replaceAll("%BUILD%", name);
    },
  };
}

if (process.argv[1] && fileURLToPath(import.meta.url) === process.argv[1]) console.log(buildName());
