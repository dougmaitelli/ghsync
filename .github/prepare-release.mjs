import { execFileSync } from "node:child_process";
import { readFileSync, writeFileSync } from "node:fs";

const { GITHUB_REF_NAME: tag, GITHUB_EVENT_NAME: event } = process.env;
const metadata = execFileSync("cargo", [
  "metadata",
  "--locked",
  "--no-deps",
  "--format-version",
  "1",
]);
const current = JSON.parse(metadata).packages.find(
  (pkg) => pkg.name === "ghsync",
).version;
if (tag === `v${current}` && !tag.includes("+")) process.exit(0);

// Monthly tags may advance several patches beyond the last manual version bump.
const stable = /^v((?:0|[1-9]\d*)\.(?:0|[1-9]\d*))\.(0|[1-9]\d*)$/;
const base = stable.exec(`v${current}`);
const next = stable.exec(tag);
if (
  event !== "workflow_dispatch" ||
  !base ||
  !next ||
  base[1] !== next[1] ||
  BigInt(next[2]) <= BigInt(base[2])
) {
  throw new Error(
    `Expected v${current} or a dispatched patch of that version, got ${tag}.`,
  );
}

for (const file of ["Cargo.toml", "Cargo.lock"]) {
  const contents = readFileSync(file, "utf8");
  const updated = contents.replace(
    /^(name = "ghsync"\r?\nversion = )"([^"]+)"/m,
    (_, prefix, version) => {
      if (version !== current)
        throw new Error(`Unexpected ${file} version: ${version}`);
      return `${prefix}"${tag.slice(1)}"`;
    },
  );
  if (updated === contents)
    throw new Error(`Missing ghsync version in ${file}`);
  writeFileSync(file, updated);
}
