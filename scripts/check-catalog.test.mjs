// Tests for scripts/check-catalog.mjs: each one builds a small git repository
// in the temp folder and runs the real script against it.
import assert from "node:assert/strict";
import { execFileSync, spawnSync } from "node:child_process";
import { chmodSync, mkdirSync, mkdtempSync, rmSync, writeFileSync } from "node:fs";
import { tmpdir } from "node:os";
import { dirname, join } from "node:path";
import { after, test } from "node:test";
import { fileURLToPath } from "node:url";

const SCRIPT = join(dirname(fileURLToPath(import.meta.url)), "check-catalog.mjs");
const made = [];
after(() => {
  for (const dir of made) rmSync(dir, { recursive: true, force: true });
});

const manifest = () => ({
  api: 1,
  name: "demo",
  version: "1.0.0",
  runtime: "process",
  powers: ["run_programs"],
  entry: {
    command: "bin/demo",
    windows: { command: "bin/windows-x64/demo.exe" },
    linux: { command: "bin/linux-x64/demo" },
  },
});

const catalog = (version = "1.0.0", requires) => ({
  name: "test",
  plugins: [
    {
      name: "demo",
      version,
      source: "./demo",
      metadata: {
        openremote: { runtime: "process", powers: ["run_programs"], ...(requires && { requires }) },
      },
    },
  ],
});

function repo() {
  const root = mkdtempSync(join(tmpdir(), "catalog-"));
  made.push(root);
  const git = (...args) =>
    execFileSync("git", args, { cwd: root, encoding: "utf8", stdio: ["ignore", "pipe", "pipe"] }).trim();
  git("init", "-q", "-b", "master");
  git("config", "user.name", "test");
  git("config", "user.email", "test@example.invalid");
  git("config", "core.autocrlf", "false");
  const write = (path, data) => {
    mkdirSync(dirname(join(root, path)), { recursive: true });
    writeFileSync(join(root, path), typeof data === "object" && !Buffer.isBuffer(data) ? JSON.stringify(data) : data);
  };
  const commit = () => {
    git("add", "-A");
    git("commit", "-q", "--allow-empty", "-m", "c");
    return git("rev-parse", "HEAD");
  };
  const check = (base) => {
    const env = { ...process.env, CATALOG_BASE: base ?? "" };
    const run = spawnSync(process.execPath, [SCRIPT, "--root", root], { env, encoding: "utf8" });
    return { code: run.status, out: run.stdout + run.stderr };
  };
  return { root, git, write, commit, check };
}

/** A repository whose one plugin passes every check. */
function good() {
  const r = repo();
  r.write(".claude-plugin/marketplace.json", catalog());
  r.write("demo/openremote.json", manifest());
  r.write("demo/program/Cargo.toml", "[package]\n");
  r.write("demo/program/src/main.rs", "fn main() {}\n");
  r.commit();
  const tree = r.git("rev-parse", "HEAD:demo/program");
  r.write("demo/bin/windows-x64/demo.exe", "binary");
  r.write("demo/bin/windows-x64/SOURCE", `${tree}\n`);
  r.write("demo/bin/linux-x64/demo", "binary");
  r.write("demo/bin/linux-x64/SOURCE", `${tree}\n`);
  // On disk as well as in git, or a later "git add" on Linux takes the mark off again.
  chmodSync(join(r.root, "demo/bin/linux-x64/demo"), 0o755);
  r.git("add", "-A");
  r.git("update-index", "--chmod=+x", "demo/bin/linux-x64/demo");
  r.git("commit", "-q", "-m", "binaries");
  r.base = r.git("rev-parse", "HEAD");
  return r;
}

const passes = (result) => assert.equal(result.code, 0, result.out);
const failsWith = (result, pattern) => {
  assert.equal(result.code, 1, result.out);
  assert.match(result.out, pattern);
};

function bump(r, version) {
  r.write("demo/openremote.json", { ...manifest(), version });
  r.write(".claude-plugin/marketplace.json", catalog(version));
}

test("a sound repository passes", () => {
  const r = good();
  passes(r.check(r.base));
});

test("shipped files changed without a new version fail", () => {
  for (const path of ["demo/ui/view.html", "demo/run.js", "demo/icon.svg", "demo/bin/windows-x64/demo.exe"]) {
    const r = good();
    r.write(path, "new");
    r.commit();
    failsWith(r.check(r.base), /demo: shipped files changed .* version is still 1\.0\.0/);
  }
});

test("uncommitted shipped changes are seen locally", () => {
  const r = good();
  r.write("demo/ui/view.html", "new");
  failsWith(r.check(r.base), /shipped files changed/);
});

test("shipped files changed with a new version pass", () => {
  const r = good();
  r.write("demo/ui/view.html", "new");
  bump(r, "1.1.0");
  r.commit();
  passes(r.check(r.base));
});

test("files users never run or see need no new version", () => {
  const r = good();
  for (const path of ["README.md", "LICENSE", "build.sh", ".gitignore", "spike/a.json", "docs/NOTES.md"]) {
    r.write(`demo/${path}`, "new");
  }
  r.commit();
  passes(r.check(r.base));
});

test("a new plugin needs no earlier version", () => {
  const r = repo();
  r.write("README.md", "empty");
  const base = r.commit();
  r.write(".claude-plugin/marketplace.json", { ...catalog() });
  r.write("demo/openremote.json", { ...manifest(), entry: undefined });
  r.commit();
  passes(r.check(base));
});

test("an all-zero or unknown before commit falls back to origin/master", () => {
  for (const before of ["0".repeat(40), "1".repeat(40), ""]) {
    const r = good();
    r.git("update-ref", "refs/remotes/origin/master", r.base);
    r.write("demo/ui/view.html", "new");
    r.commit();
    failsWith(r.check(before), /shipped files changed/);
  }
});

test("with no base at all the version check says it was skipped", () => {
  const r = good();
  const result = r.check("");
  passes(result);
  assert.match(result.out, /version check skipped/);
});

test("a binary built from older source is stale", () => {
  const r = good();
  r.write("demo/program/src/main.rs", "fn main() { todo!() }\n");
  r.commit();
  failsWith(r.check(r.base), /demo\/bin\/windows-x64: stale/);
});

test("a binary without SOURCE fails", () => {
  const r = good();
  r.git("rm", "-q", "demo/bin/linux-x64/SOURCE");
  r.git("commit", "-q", "-m", "x");
  failsWith(r.check(r.base), /demo\/bin\/linux-x64: no SOURCE/);
});

test("a binary naming a build machine's folders fails", () => {
  const leaks = [
    "xx C:\\Users\\someone\\.cargo\\registry xx",
    "xx /Users/someone/.cargo/registry xx",
    "xx /home/someone/.cargo/registry xx",
    Buffer.from("C:\\Users\\someone\\x", "utf16le"),
  ];
  for (const leak of leaks) {
    const r = good();
    r.write("demo/bin/windows-x64/demo.exe", leak);
    bump(r, "1.1.0");
    r.commit();
    failsWith(r.check(r.base), /demo\/bin\/windows-x64\/demo\.exe: contains a build-machine path/);
  }
});

test("well-known shared folders are not build-machine paths", () => {
  const r = good();
  r.write("demo/bin/windows-x64/demo.exe", "/home/linuxbrew/.linuxbrew/bin C:\\Users\\Public\\x /Users/Shared/x");
  // The compiler copies short constants in pieces, so "/home/li" can stand alone.
  r.write("demo/bin/linux-x64/demo", "H/home/liI\u0007H]");
  bump(r, "1.1.0");
  r.commit();
  passes(r.check(r.base));
});

test("catalog requires must match the manifest and be known", () => {
  const cases = [
    [["turn_hooks"], undefined, /requires \[turn_hooks\] !== openremote\.json requires \[\]/],
    [undefined, ["turn_hooks"], /requires \[\] !== openremote\.json requires \[turn_hooks\]/],
    [["teleport"], ["teleport"], /unknown requires word "teleport"/],
    ["turn_hooks", "turn_hooks", /requires must be an array/],
  ];
  for (const [inCatalog, inManifest, pattern] of cases) {
    const r = good();
    r.write(".claude-plugin/marketplace.json", catalog("1.0.0", inCatalog));
    r.write("demo/openremote.json", { ...manifest(), requires: inManifest });
    failsWith(r.check(r.base), pattern);
  }
  const r = good();
  r.write(".claude-plugin/marketplace.json", catalog("1.1.0", ["turn_hooks", "chat_deleted", "turn_kinds", "plugin_setup", "harness_icon"]));
  r.write("demo/openremote.json", { ...manifest(), version: "1.1.0", requires: ["harness_icon", "plugin_setup", "turn_kinds", "chat_deleted", "turn_hooks"] });
  passes(r.check(r.base));
});

test("an entry with a min_version is listed apart and matches its manifest", () => {
  const listed = (list, inCatalog, inManifest) => {
    const r = good();
    const { plugins, ...rest } = catalog("1.1.0");
    const demo = plugins[0];
    if (inCatalog) demo.metadata.openremote.min_version = inCatalog;
    // The older list may not be empty, so another plugin holds it.
    const spare = { ...demo, name: "spare", source: "./spare", metadata: { openremote: { runtime: "content", powers: [] } } };
    r.write("spare/openremote.json", { api: 1, name: "spare", version: "1.1.0", runtime: "content", powers: [] });
    r.write(".claude-plugin/marketplace.json", { ...rest, plugins: [spare], [list]: list === "plugins" ? [spare, demo] : [demo] });
    r.write("demo/openremote.json", { ...manifest(), version: "1.1.0", min_version: inManifest });
    r.commit();
    return r.check(r.base);
  };
  passes(listed("newer_plugins", "0.6.22", "0.6.22"));
  failsWith(listed("plugins", "0.6.22", "0.6.22"), /belongs in newer_plugins/);
  failsWith(listed("newer_plugins", undefined, undefined), /belongs in newer_plugins/);
  failsWith(listed("newer_plugins", "0.6.22", "0.6.23"), /min_version 0\.6\.22 !== openremote\.json min_version 0\.6\.23/);
  failsWith(listed("newer_plugins", "0.6", "0.6"), /is not an RMA version/);
});

test("a folder left out of the catalog is still checked", () => {
  const r = good();
  r.write("spare/openremote.json", { ...manifest(), name: "spare", requires: ["teleport"] });
  r.write("spare/.claude-plugin/plugin.json", { name: "spare", version: "0.9.0" });
  const result = r.check(r.base);
  failsWith(result, /spare\/openremote\.json: unknown requires word "teleport"/);
  assert.match(result.out, /spare\/\.claude-plugin\/plugin\.json: version "0\.9\.0"/);
  assert.match(result.out, /spare: windows program "bin\/windows-x64\/demo\.exe" is not in the repository/);
});

test("a named platform program must be in the repository", () => {
  const r = good();
  r.git("rm", "-q", "--cached", "demo/bin/linux-x64/demo");
  r.git("commit", "-q", "-m", "x");
  failsWith(r.check(r.base), /linux program "bin\/linux-x64\/demo" is not in the repository/);
});

test("a named platform driver and harness icon must be in the repository", () => {
  const r = good();
  r.write("demo/openremote.json", {
    ...manifest(),
    version: "1.1.0",
    harness: { driver: { windows: "bin/windows-x64/missing.exe", default: "bin/demo" }, icon: "icon.svg" },
  });
  r.write(".claude-plugin/marketplace.json", catalog("1.1.0"));
  const result = r.check(r.base);
  failsWith(result, /windows driver "bin\/windows-x64\/missing\.exe" is not in the repository/);
  assert.match(result.out, /harness icon "icon\.svg" is not in the repository/);
  assert.doesNotMatch(result.out, /default driver/);
});

test("a non-Windows binary must be executable in the index", () => {
  const r = good();
  r.git("update-index", "--chmod=-x", "demo/bin/linux-x64/demo");
  r.git("commit", "-q", "-m", "x");
  failsWith(r.check(r.base), /demo\/bin\/linux-x64\/demo: mode 100644, must be 100755/);
});

test("a base that already has the new version does not excuse an unbumped branch", () => {
  const r = good();
  r.git("checkout", "-q", "-b", "other");
  bump(r, "1.1.0");
  const tip = r.commit();
  r.git("checkout", "-q", "-b", "work", r.base);
  r.write("demo/ui/view.html", "new");
  r.commit();
  failsWith(r.check(tip), /shipped files changed .* version is still 1\.0\.0/);
  bump(r, "1.1.0");
  r.commit();
  failsWith(r.check(tip), /shipped files changed .* version is still 1\.1\.0/);
  bump(r, "1.2.0");
  r.commit();
  passes(r.check(tip));
});

test("a given base that is gone, with origin/master at HEAD, is not a pass", () => {
  const r = good();
  r.write("demo/ui/view.html", "new");
  r.git("update-ref", "refs/remotes/origin/master", r.commit());
  failsWith(r.check("1".repeat(40)), /base commit 1{40} .* cannot check versions/);
  const first = r.check("0".repeat(40));
  passes(first);
  assert.match(first.out, /version check skipped/);
});

function move(r, version) {
  r.git("mv", "demo", "demo2");
  const moved = catalog(version);
  moved.plugins[0].source = "./demo2";
  r.write(".claude-plugin/marketplace.json", moved);
  r.write("demo2/openremote.json", { ...manifest(), version });
}

test("a renamed plugin folder is still version checked", () => {
  const r = good();
  move(r, "1.0.0");
  r.write("demo2/ui/view.html", "new");
  r.commit();
  failsWith(r.check(r.base), /demo2: shipped files changed \(ui\/view\.html\) but the version is still 1\.0\.0/);
});

test("renaming a folder without changing what ships needs no new version", () => {
  const r = good();
  move(r, "1.0.0");
  r.commit();
  const result = r.check(r.base);
  assert.doesNotMatch(result.out, /shipped files changed/);
});
