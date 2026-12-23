// Checks on what a plugin ships, against git: versions, committed binaries,
// "requires" and the files the manifest names. Used by check-catalog.mjs and
// by build.sh (`node release-checks.mjs scan <file>`).
import { execFileSync } from "node:child_process";
import { existsSync, readFileSync } from "node:fs";
import { pathToFileURL } from "node:url";
import { join, posix, resolve } from "node:path";

/** The words a host knows in "requires". */
export const KNOWN_REQUIRES = new Set([
  "turn_hooks",
  "tool_hooks",
  "harness_icon",
  "chat_deleted",
  "turn_kinds",
  "plugin_setup",
  "wasm_hooks",
  "js_hooks",
  "network_hosts",
]);

const PLATFORMS = ["windows-x64", "linux-x64", "macos"];

// Under a plugin folder, these are never run or seen by users.
const UNSHIPPED_DIRS = /^(program|driver|spike)\//;
const UNSHIPPED_FILES = /(^|\/)(LICENSE|build\.sh|\.gitignore)$|\.md$/;

// Folders with these names are the same on every computer.
const SHARED_HOMES = new Set(["linuxbrew", "Public", "Shared", "Default"]);
// A leaked path is of a file, so something follows the folder. Without that, a
// constant the compiler cut into 8-byte pieces ("/home/li" + "nuxbrew/") reads
// as somebody's home.
const HOME_PATH = /(?:[\\/]+Users[\\/]+|\/home\/)([A-Za-z0-9_][^\\/\x00-\x1f"<>|:*?]*)(?=[\\/])/g;

// Windows also stores paths as UTF-16, at either alignment.
function texts(bytes) {
  return [bytes.toString("latin1"), bytes.toString("utf16le"), bytes.subarray(1).toString("utf16le")];
}

function homePaths(text) {
  return [...text.matchAll(HOME_PATH)].filter((m) => !SHARED_HOMES.has(m[1]));
}

/** True when the bytes name a folder of the computer that built them. */
export function namesBuildMachine(bytes) {
  return texts(bytes).some((text) => homePaths(text).length > 0);
}

/** The first few places that do, with the text around them. */
function leaks(bytes) {
  const found = texts(bytes).flatMap((text) =>
    homePaths(text).map((m) => JSON.stringify(text.slice(Math.max(0, m.index - 24), m.index + 72))),
  );
  return [...new Set(found)].slice(0, 5);
}

function git(root, ...args) {
  try {
    return execFileSync("git", ["-c", "core.quotepath=off", ...args], {
      cwd: root,
      encoding: "utf8",
      maxBuffer: 64 * 1024 * 1024,
      stdio: ["ignore", "pipe", "ignore"],
    });
  } catch {
    return null;
  }
}

/**
 * The commit to compare versions against: `given`, else origin/master. A
 * fallback that is HEAD itself would compare a push with itself, so then a
 * `given` that cannot be found is a failure and an all-zero one skips the check.
 */
function baseCommit(root, given, fail, note) {
  const find = (ref) => git(root, "rev-parse", "--verify", "--quiet", `${ref}^{commit}`)?.trim();
  const zero = /^0+$/.test(given ?? "");
  const found = given && !zero ? find(given) : undefined;
  if (found) return found;
  const fallback = find("origin/master");
  if (!given) {
    if (!fallback) note("version check skipped: no base commit (set CATALOG_BASE or fetch origin/master)");
    return fallback;
  }
  if (fallback && fallback !== find("HEAD")) return fallback;
  if (zero) note("version check skipped: there is no earlier commit to compare with");
  else fail(`base commit ${given} is not in this checkout: cannot check versions`);
  return null;
}

function json(text) {
  try {
    return JSON.parse(text);
  } catch {
    return null;
  }
}

/** A plugin's folder and version at a commit, found by its name in that catalog. */
function released(root, commit, name, folder) {
  const catalog = json(git(root, "show", `${commit}:.claude-plugin/marketplace.json`) ?? "");
  const source = [catalog?.newer_plugins, catalog?.plugins].flat().find((entry) => entry?.name === name)?.source;
  const at = typeof source === "string" ? posix.normalize(source).replace(/\/$/, "") : folder;
  const manifest = json(git(root, "show", `${commit}:${at}/openremote.json`) ?? "");
  return manifest && { folder: at, version: manifest.version };
}

/** Paths under `folder` that differ from `old` at `since`; a plain move is no change. */
function changedSince(root, since, old, folder) {
  const paths = [];
  const diff = git(root, "diff", "--name-status", "-M", since, "--", ...new Set([old, folder])) ?? "";
  for (const line of diff.split("\n").filter(Boolean)) {
    const [status, from, to] = line.split("\t");
    if (status === "R100" && from.slice(old.length) === to.slice(folder.length)) continue;
    paths.push(to ? to.slice(folder.length + 1) : from.slice((from.startsWith(`${folder}/`) ? folder : old).length + 1));
  }
  const untracked = git(root, "ls-files", "--others", "--exclude-standard", "--", folder) ?? "";
  return paths.concat(untracked.split("\n").filter(Boolean).map((path) => path.slice(folder.length + 1)));
}

// The version must differ from the one at the base and the one where this work
// left it: the base may have moved to a new version of its own since.
function checkVersion(root, name, folder, version, base, fail) {
  const since = git(root, "merge-base", base, "HEAD")?.trim() || base;
  const before = released(root, since, name, folder);
  const taken = [released(root, base, name, folder), before].some((at) => at && at.version === version);
  if (!taken) return;
  // Against the working tree, so uncommitted changes are seen before a commit.
  const changed = changedSince(root, since, before?.folder ?? folder, folder).filter(
    (path) => !UNSHIPPED_DIRS.test(path) && !UNSHIPPED_FILES.test(path),
  );
  if (changed.length > 0) {
    fail(
      `${folder}: shipped files changed (${changed.slice(0, 5).join(", ")}${changed.length > 5 ? ", ..." : ""}) but the version is still ${version}`,
    );
  }
}

/** Every tracked file as path -> mode. */
function trackedFiles(root) {
  const files = new Map();
  for (const line of (git(root, "ls-files", "-s", "-z") ?? "").split("\0")) {
    const tab = line.indexOf("\t");
    if (tab > 0) files.set(line.slice(tab + 1), line.slice(0, 6));
  }
  return files;
}

function checkBinaries(root, folder, files, fail) {
  const crate = ["program", "driver"].find((dir) => files.has(`${folder}/${dir}/Cargo.toml`) || existsSync(join(root, folder, dir, "Cargo.toml")));
  for (const platform of PLATFORMS) {
    const dir = `${folder}/bin/${platform}`;
    const binaries = [...files.keys()].filter((p) => p.startsWith(`${dir}/`) && p !== `${dir}/SOURCE`);
    if (binaries.length === 0) continue;

    for (const path of binaries) {
      const full = join(root, path);
      if (!existsSync(full)) {
        fail(`${path}: tracked but missing from the folder`);
      } else if (namesBuildMachine(readFileSync(full))) {
        fail(`${path}: contains a build-machine path (a user's home folder)`);
      }
      if (platform !== "windows-x64" && files.get(path) !== "100755") {
        fail(`${path}: mode ${files.get(path)}, must be 100755 (git update-index --chmod=+x ${path})`);
      }
    }

    if (!crate) {
      fail(`${dir}: no program/ or driver/ crate to check the binaries against`);
      continue;
    }
    const source = join(root, dir, "SOURCE");
    const tree = git(root, "rev-parse", `HEAD:${folder}/${crate}`)?.trim();
    if (!files.has(`${dir}/SOURCE`) || !existsSync(source)) {
      fail(`${dir}: no SOURCE naming the ${crate}/ tree it was built from`);
    } else if (readFileSync(source, "utf8").trim() !== tree) {
      fail(`${dir}: stale, not built from ${folder}/${crate} as committed (${tree})`);
    }
  }
}

function requiresList(value, label, fail) {
  if (value === undefined) return [];
  if (!Array.isArray(value) || value.some((word) => typeof word !== "string")) {
    fail(`${label}: requires must be an array of words`);
    return null;
  }
  for (const word of value) {
    if (!KNOWN_REQUIRES.has(word)) fail(`${label}: unknown requires word ${JSON.stringify(word)}`);
  }
  return [...new Set(value)].sort();
}

function checkMinVersion(entry, manifest, fail) {
  const listed = entry.metadata?.openremote?.min_version;
  const asked = manifest.min_version;
  if (asked !== undefined && !/^\d+\.\d+\.\d+$/.test(asked)) {
    fail(`${entry.name}/openremote.json: min_version ${JSON.stringify(asked)} is not an RMA version such as 0.6.22`);
  }
  if (listed !== asked) {
    fail(`marketplace.json ${entry.name}: min_version ${listed ?? "(none)"} !== openremote.json min_version ${asked ?? "(none)"}`);
  }
}

function checkRequires(entry, manifest, fail) {
  const listed = requiresList(entry.metadata?.openremote?.requires, `marketplace.json ${entry.name}`, fail);
  const asked = requiresList(manifest.requires, `${entry.name}/openremote.json`, fail);
  if (listed && asked && listed.join() !== asked.join()) {
    fail(`marketplace.json ${entry.name}: requires [${listed.join(", ")}] !== openremote.json requires [${asked.join(", ")}]`);
  }
}

function checkNamedFiles(folder, manifest, files, fail) {
  const named = [];
  for (const system of ["windows", "macos", "linux"]) {
    const command = manifest.entry?.[system]?.command;
    if (command !== undefined) named.push([`${system} program`, command]);
  }
  for (const system of ["windows", "win32", "macos", "darwin", "linux"]) {
    const driver = manifest.harness?.driver?.[system];
    if (driver !== undefined) named.push([`${system} driver`, driver]);
  }
  const icon = manifest.harness?.icon;
  if (icon !== undefined) {
    named.push(["harness icon", icon]);
    if (!/\.(svg|png)$/.test(String(icon))) fail(`${folder}: harness icon must be an .svg or .png`);
  }
  for (const [what, value] of named) {
    const path = String(value)
      .replace(/^\$\{OPENREMOTE_PLUGIN_ROOT\}\//, "")
      .replace(/^\.\//, "");
    if (!files.has(`${folder}/${path}`)) {
      fail(`${folder}: ${what} "${value}" is not in the repository`);
    }
  }
}

/**
 * Run the checks for every catalog entry. `plugins` is a list of
 * { entry, manifest, folder } with `folder` relative to the repository.
 */
export function checkReleases(root, plugins, givenBase, fail, note) {
  const files = trackedFiles(root);
  const base = baseCommit(root, givenBase, fail, note);
  for (const { entry, manifest, folder } of plugins) {
    if (base) checkVersion(root, entry.name, folder, manifest.version, base, fail);
    checkMinVersion(entry, manifest, fail);
    checkRequires(entry, manifest, fail);
    checkBinaries(root, folder, files, fail);
    checkNamedFiles(folder, manifest, files, fail);
  }
}

if (process.argv[1] && import.meta.url === pathToFileURL(resolve(process.argv[1])).href) {
  const [command, ...paths] = process.argv.slice(2);
  if (command !== "scan" || paths.length === 0) {
    console.error("usage: node release-checks.mjs scan <file>...");
    process.exit(2);
  }
  const leaking = paths.filter((path) => namesBuildMachine(readFileSync(path)));
  for (const path of leaking) {
    console.error(`${path}: contains a build-machine path (a user's home folder)`);
    for (const place of leaks(readFileSync(path))) console.error(`  ${place}`);
  }
  process.exit(leaking.length > 0 ? 1 : 0);
}
