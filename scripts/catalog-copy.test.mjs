// What a person reads in Discover and in a plugin's settings.
import assert from "node:assert/strict";
import { existsSync, readdirSync, readFileSync } from "node:fs";
import { dirname, join } from "node:path";
import { test } from "node:test";
import { fileURLToPath } from "node:url";

const ROOT = join(dirname(fileURLToPath(import.meta.url)), "..");
const read = (path) => readFileSync(join(ROOT, path), "utf8");
const catalog = JSON.parse(read(".claude-plugin/marketplace.json"));
const folders = readdirSync(ROOT).filter((name) => existsSync(join(ROOT, name, "openremote.json")));

test("the words shown to a person say App, never the internal word", () => {
  const shown = [];
  for (const entry of [...catalog.plugins, ...catalog.newer_plugins]) shown.push(entry.description, entry.category);
  for (const folder of folders) {
    const manifest = JSON.parse(read(`${folder}/openremote.json`));
    shown.push(manifest.description);
    for (const setting of manifest.contributes?.settings ?? []) shown.push(setting.label, setting.help);
  }
  const view = read("worktrunk/ui/view.html");
  shown.push(...view.matchAll(/<label[^>]*>([^<]+)</g).map((m) => m[1]));
  shown.push(...view.matchAll(/placeholder="([^"]*)"/g).map((m) => m[1]));
  for (const words of shown) assert.doesNotMatch(words ?? "", /harness|openremote can/i);
});

test("Hindsight is listed only where an RMA too old for it does not look", () => {
  assert.ok(!catalog.plugins.some((entry) => entry.name === "hindsight"));
  assert.ok(catalog.newer_plugins.some((entry) => entry.name === "hindsight"));
});
