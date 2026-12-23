// scripts/build.sh must never stamp SOURCE onto a build of uncommitted
// source. It refuses before cargo runs, so these need no Rust.
import assert from "node:assert/strict";
import { execFileSync, spawnSync } from "node:child_process";
import { copyFileSync, existsSync, mkdirSync, mkdtempSync, rmSync, writeFileSync } from "node:fs";
import { tmpdir } from "node:os";
import { dirname, join } from "node:path";
import { after, test } from "node:test";
import { fileURLToPath } from "node:url";

const SCRIPT = join(dirname(fileURLToPath(import.meta.url)), "build.sh");
const made = [];
after(() => {
  for (const dir of made) rmSync(dir, { recursive: true, force: true });
});

function repo() {
  const root = mkdtempSync(join(tmpdir(), "build-"));
  made.push(root);
  const git = (...args) => execFileSync("git", args, { cwd: root, stdio: "ignore" });
  git("init", "-q");
  git("config", "user.name", "test");
  git("config", "user.email", "test@example.invalid");
  mkdirSync(join(root, "scripts"));
  copyFileSync(SCRIPT, join(root, "scripts/build.sh"));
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
