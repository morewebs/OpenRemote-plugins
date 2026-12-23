// scripts/build.sh must never stamp SOURCE onto a build of uncommitted
// source. It refuses before cargo runs, so these need no Rust.
import assert from "node:assert/strict";
import { execFileSync, spawnSync } from "node:child_process";
import { chmodSync, copyFileSync, existsSync, mkdirSync, mkdtempSync, readFileSync, rmSync, writeFileSync } from "node:fs";
import { tmpdir } from "node:os";
import { dirname, join } from "node:path";
import { after, test } from "node:test";
import { fileURLToPath } from "node:url";

const SCRIPT = join(dirname(fileURLToPath(import.meta.url)), "build.sh");
const made = [];
after(() => {
  for (const dir of made) rmSync(dir, { recursive: true, force: true });
});

function repo(prefix = "build-") {
  const root = mkdtempSync(join(tmpdir(), prefix));
  made.push(root);
  const git = (...args) => execFileSync("git", args, { cwd: root, stdio: "ignore" });
  git("init", "-q");
  git("config", "user.name", "test");
  git("config", "user.email", "test@example.invalid");
  mkdirSync(join(root, "scripts"));
  copyFileSync(SCRIPT, join(root, "scripts/build.sh"));
  copyFileSync(join(dirname(SCRIPT), "release-checks.mjs"), join(root, "scripts/release-checks.mjs"));
  mkdirSync(join(root, "demo/program/src"), { recursive: true });
  writeFileSync(join(root, "demo/program/Cargo.toml"), "[package]\n");
  writeFileSync(join(root, "demo/program/src/main.rs"), "fn main() {}\n");
  git("add", "-A");
  git("commit", "-q", "-m", "c");
  return root;
}

function build(root) {
  const run = spawnSync("sh", ["scripts/build.sh", "demo", "demo"], { cwd: root, encoding: "utf8" });
  return { code: run.status, out: run.stdout + run.stderr };
}

for (const [what, path] of [
  ["a changed source file", "demo/program/src/main.rs"],
  ["an untracked source file", "demo/program/src/extra.rs"],
]) {
  test(`refuses ${what}`, () => {
    const root = repo();
    writeFileSync(join(root, path), "// new\n");
    const result = build(root);
    assert.notEqual(result.code, 0, result.out);
    assert.match(result.out, /uncommitted changes in demo\/program/);
    assert.equal(existsSync(join(root, "demo/bin")), false);
  });
}

// Stand-ins for the tools build.sh runs, so each system's branch runs anywhere.
// The paths they are given all hold spaces.
const STUBS = {
  uname: 'printf "%s\\n" "$FAKE_SYSTEM"',
  cygpath: 'for last; do :; done\nprintf "%s" "$last"',
  "musl-gcc": "exit 0",
  cargo: `case "$1" in
  metadata) printf '{"target_directory":"%s"}' "$PWD/out dir" ;;
  fetch) mkdir -p "$CARGO_HOME/registry/src/index" ;;
  build)
    printf '%s\\n' "$CFLAGS" "\${CC_SHELL_ESCAPED_FLAGS:-}" >cflags.log
    while [ "$1" != --target ]; do shift; done
    mkdir -p "out dir/$2/release"
    echo binary >"out dir/$2/release/demo"
    echo binary >"out dir/$2/release/demo.exe" ;;
esac`,
  lipo: 'out=$3\nshift 3\ncat "$@" >"$out"',
};

function fakeBuild(system) {
  const root = repo("build with space-");
  const bin = join(root, "stubs");
  mkdirSync(bin);
  for (const [name, body] of Object.entries(STUBS)) {
    writeFileSync(join(bin, name), `#!/bin/sh\n${body}\n`);
    chmodSync(join(bin, name), 0o755);
  }
  const run = spawnSync(
    "sh",
    ["-c", 'PATH="$PWD/stubs:$PATH"; CARGO_HOME="$PWD/cargo home"; export PATH CARGO_HOME; sh scripts/build.sh demo demo'],
    { cwd: root, encoding: "utf8", env: { ...process.env, FAKE_SYSTEM: system, CFLAGS: "" } },
  );
  assert.equal(run.status, 0, run.stdout + run.stderr);
  const [cflags, escaped] = readFileSync(join(root, "demo/cflags.log"), "utf8").split("\n");
  return { root, cflags, escaped };
}

test("Windows trims the registry even before anything was downloaded", () => {
  const { cflags, escaped } = fakeBuild("MINGW64_NT");
  assert.match(cflags, /'-d1trimfile:[^']*cargo home\/registry\/src\/index\\'/);
  assert.equal(escaped, "1");
});

test("macOS builds from folders with spaces", () => {
  const { root, cflags, escaped } = fakeBuild("Darwin");
  assert.match(cflags, /'-ffile-prefix-map=[^']*cargo home=\/cargo'/);
  assert.equal(escaped, "1");
  assert.equal(readFileSync(join(root, "demo/bin/macos/demo"), "utf8"), "binary\nbinary\n");
});

test("Linux builds from folders with spaces", () => {
  const { root } = fakeBuild("Linux");
  assert.equal(existsSync(join(root, "demo/bin/linux-x64/demo")), true);
});

test("every matrix entry that adds a plugin says where it runs", () => {
  const yml = readFileSync(join(dirname(SCRIPT), "../.github/workflows/binaries.yml"), "utf8");
  const include = yml.slice(yml.indexOf("include:"), yml.indexOf("runs-on:"));
  const added = include.split(/^ {10}- /m).slice(1).filter((item) => /\bplugin:/.test(item));
  assert.ok(added.length > 0);
  for (const item of added) {
    assert.match(item, /\bos:/);
    assert.match(item, /\btargets:/);
  }
});
