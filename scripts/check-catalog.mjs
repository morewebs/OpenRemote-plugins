#!/usr/bin/env node
/**
 * Validates .claude-plugin/marketplace.json against every plugin folder's
 * openremote.json (and optional .claude-plugin/plugin.json), and what each
 * plugin ships against git (release-checks.mjs).
 *
 * Zero dependencies; runs in CI and locally via `node scripts/check-catalog.mjs`.
 * CATALOG_BASE names the commit versions are compared against (default:
 * origin/master). `--root <dir>` checks another repository (the tests).
 */

import { existsSync, readdirSync, readFileSync, statSync } from "node:fs";
import { dirname, isAbsolute, join, relative, resolve } from "node:path";
import { fileURLToPath } from "node:url";
import { checkReleases } from "./release-checks.mjs";

const rootArg = process.argv.indexOf("--root");
const ROOT =
  rootArg > 0 ? resolve(process.argv[rootArg + 1]) : resolve(dirname(fileURLToPath(import.meta.url)), "..");
const CATALOG_PATH = join(ROOT, ".claude-plugin", "marketplace.json");
const KNOWN_POWERS = new Set([
  "run_programs",
  "read_chats",
  "agent_tools",
  "network",
  "microphone",
]);
const KNOWN_RUNTIMES = new Set(["process", "js", "wasm", "content"]);

const errors = [];
const fail = (msg) => errors.push(msg);
const plugins = [];

function readJson(filePath, label) {
  if (!existsSync(filePath)) {
    fail(`${label}: missing file (${relative(ROOT, filePath)})`);
    return null;
  }
  try {
    return JSON.parse(readFileSync(filePath, "utf8"));
  } catch (err) {
    fail(`${label}: invalid JSON (${err.message})`);
    return null;
  }
}

function insideRepo(relPath, baseDir = ROOT) {
  if (typeof relPath !== "string" || relPath.trim() === "" || isAbsolute(relPath)) {
    return null;
  }
  const full = resolve(baseDir, relPath);
  const rel = relative(ROOT, full);
  if (rel.startsWith("..") || isAbsolute(rel)) return null;
  return full;
}

function normalizePowers(list, label) {
  if (!Array.isArray(list)) {
    fail(`${label}: powers must be an array`);
    return null;
  }
  const seen = new Set();
  for (const p of list) {
    if (typeof p !== "string" || !KNOWN_POWERS.has(p)) {
      fail(`${label}: unknown power ${JSON.stringify(p)}`);
    } else if (seen.has(p)) {
      fail(`${label}: duplicate power ${JSON.stringify(p)}`);
    }
    seen.add(p);
  }
  return [...seen].sort();
}

const catalog = readJson(CATALOG_PATH, "marketplace.json");
if (catalog) {
  if (typeof catalog.name !== "string" || !catalog.name.trim()) {
    fail("marketplace.json: missing top-level name");
  }
  if (!Array.isArray(catalog.plugins) || catalog.plugins.length === 0) {
    fail("marketplace.json: plugins must be a non-empty array");
  } else {
    const seenNames = new Set();
    // RMA up to 0.6.21 reads "plugins" only, so what needs a later one is
    // listed apart, where those never show it.
    const newer = catalog.newer_plugins ?? [];
    if (!Array.isArray(newer)) fail("marketplace.json: newer_plugins must be an array");
    const lists = { plugins: catalog.plugins, newer_plugins: Array.isArray(newer) ? newer : [] };
    const entries = Object.entries(lists).flatMap(([list, all]) => all.map((entry, idx) => [list, idx, entry]));
    for (const [list, idx, entry] of entries) {
      const label = `marketplace.json ${list}[${idx}] (${entry?.name ?? "unnamed"})`;
      const hasMin = entry?.metadata?.openremote?.min_version !== undefined;
      if (hasMin !== (list === "newer_plugins")) {
        fail(`${label}: an entry belongs in newer_plugins when, and only when, it has a min_version`);
      }
      if (typeof entry?.name !== "string" || !entry.name.trim()) {
        fail(`${label}: missing plugin name`);
        continue;
      }
      if (seenNames.has(entry.name)) {
        fail(`${label}: duplicate plugin name "${entry.name}"`);
      }
      seenNames.add(entry.name);

      if (typeof entry.version !== "string" || !entry.version.trim()) {
        fail(`${label}: missing version`);
      }

      const sourceDir = insideRepo(entry.source);
      if (!sourceDir || !existsSync(sourceDir) || !statSync(sourceDir).isDirectory()) {
        fail(`${label}: source path "${entry.source}" does not exist as a directory inside repo`);
        continue;
      }

      const meta = entry.metadata?.openremote;
      if (!meta || typeof meta !== "object") {
        fail(`${label}: missing metadata.openremote object`);
        continue;
      }
      if (!KNOWN_RUNTIMES.has(meta.runtime)) {
        fail(`${label}: unknown metadata.openremote.runtime "${meta.runtime}"`);
      }
      if (meta.icon !== undefined) {
        const iconPath = insideRepo(meta.icon);
        if (!iconPath || !existsSync(iconPath) || !statSync(iconPath).isFile()) {
          fail(`${label}: metadata.openremote.icon "${meta.icon}" does not exist`);
        }
      }

      const manifest = readJson(join(sourceDir, "openremote.json"), `${entry.name}/openremote.json`);
      if (!manifest) continue;
      plugins.push({ entry, manifest, folder: relative(ROOT, sourceDir).replaceAll("\\", "/") });

      if (manifest.name !== entry.name) {
        fail(`${label}: name "${entry.name}" !== openremote.json name "${manifest.name}"`);
      }
      if (manifest.version !== entry.version) {
        fail(`${label}: version "${entry.version}" !== openremote.json version "${manifest.version}"`);
      }
      if (manifest.runtime !== meta.runtime) {
        fail(`${label}: runtime "${meta.runtime}" !== openremote.json runtime "${manifest.runtime}"`);
      }

      const catalogPowers = normalizePowers(meta.powers, `${label} metadata.openremote`);
      const manifestPowers = normalizePowers(manifest.powers, `${entry.name}/openremote.json`);
      if (
        catalogPowers &&
        manifestPowers &&
        JSON.stringify(catalogPowers) !== JSON.stringify(manifestPowers)
      ) {
        fail(
          `${label}: powers [${catalogPowers.join(", ")}] !== openremote.json powers [${manifestPowers.join(", ")}]`,
        );
      }

      // Check local JS/UI contribution entry files exist inside the plugin directory.
      if (manifest.runtime === "js" && typeof manifest.entry === "string") {
        const entryFile = insideRepo(manifest.entry, sourceDir);
        if (!entryFile || !existsSync(entryFile) || !statSync(entryFile).isFile()) {
          fail(`${entry.name}/openremote.json: entry "${manifest.entry}" not found`);
        }
      }
      for (const section of ["views", "composer_inputs"]) {
        const items = manifest.contributes?.[section];
        if (!Array.isArray(items)) continue;
        for (const item of items) {
          if (typeof item?.entry === "string") {
            const uiFile = insideRepo(item.entry, sourceDir);
            if (!uiFile || !existsSync(uiFile) || !statSync(uiFile).isFile()) {
              fail(`${entry.name}/openremote.json: contributes.${section} entry "${item.entry}" not found`);
            }
          }
        }
      }

      // If the plugin ships a .claude-plugin/plugin.json, verify it agrees with marketplace.json.
      const claudePluginPath = join(sourceDir, ".claude-plugin", "plugin.json");
      if (existsSync(claudePluginPath)) {
        const pluginMeta = readJson(claudePluginPath, `${entry.name}/.claude-plugin/plugin.json`);
        if (pluginMeta) {
          if (pluginMeta.name !== entry.name) {
            fail(`${entry.name}/.claude-plugin/plugin.json: name "${pluginMeta.name}" !== "${entry.name}"`);
          }
          if (pluginMeta.version !== entry.version) {
            fail(`${entry.name}/.claude-plugin/plugin.json: version "${pluginMeta.version}" !== "${entry.version}"`);
          }
          if (entry.homepage && pluginMeta.homepage && pluginMeta.homepage !== entry.homepage) {
            fail(
              `${entry.name}/.claude-plugin/plugin.json: homepage "${pluginMeta.homepage}" !== marketplace "${entry.homepage}"`,
            );
          }
        }
      }
    }
  }
}

// A folder with a manifest that the catalog leaves out (not offered yet) still
// ships from git, so it is held to the same release checks.
const listed = new Set(plugins.map((plugin) => plugin.folder));
for (const dir of readdirSync(ROOT, { withFileTypes: true })) {
  if (!dir.isDirectory() || listed.has(dir.name)) continue;
  if (!existsSync(join(ROOT, dir.name, "openremote.json"))) continue;
  const manifest = readJson(join(ROOT, dir.name, "openremote.json"), `${dir.name}/openremote.json`);
  if (!manifest) continue;
  const claudePath = join(ROOT, dir.name, ".claude-plugin", "plugin.json");
  if (existsSync(claudePath)) {
    const version = readJson(claudePath, `${dir.name}/.claude-plugin/plugin.json`)?.version;
    if (version !== manifest.version) {
      fail(`${dir.name}/.claude-plugin/plugin.json: version "${version}" !== openremote.json version "${manifest.version}"`);
    }
  }
  const entry = { name: manifest.name, metadata: { openremote: { requires: manifest.requires, min_version: manifest.min_version } } };
  plugins.push({ entry, manifest, folder: dir.name });
}

checkReleases(ROOT, plugins, process.env.CATALOG_BASE, fail, (msg) => console.log(msg));

if (errors.length > 0) {
  console.error(`Catalog check FAILED (${errors.length} issue${errors.length === 1 ? "" : "s"}):`);
  for (const err of errors) {
    console.error(`  - ${err}`);
  }
  process.exit(1);
}

console.log(`Catalog check passed: ${catalog.plugins.length + (catalog.newer_plugins?.length ?? 0)} plugins verified against manifests.`);
