// Dictation's plugin page, run with a stand-in for RMA and the browser.
import assert from "node:assert/strict";
import { readFileSync } from "node:fs";
import { test } from "node:test";

const source = readFileSync(new URL("../dictation/dictation.js", import.meta.url), "utf8");

/** Clicks the microphone once and says what happened. */
async function click(baseUrl, apiKey) {
  const seen = { toasts: [], settingsOpened: false, microphone: false };
  let onClick;
  const openremote = {
    composer: {
      onClick: (handler) => (onClick = handler),
      setState: async () => {},
    },
    settings: {
      get: async () => ({ values: { base_url: baseUrl }, secrets: apiKey ? { api_key: "set" } : {} }),
    },
    ui: {
      toast: (words) => seen.toasts.push(words),
      openSettings: async () => (seen.settingsOpened = true),
    },
  };
  const navigator = {
    mediaDevices: {
      getUserMedia: async () => {
        seen.microphone = true;
        // Nothing more to test once the microphone is asked for.
        throw Object.assign(new Error("none"), { name: "NotFoundError" });
      },
    },
  };
  new Function("openremote", "navigator", source)(openremote, navigator);
  onClick({ input: "dictate", composer: "c1" });
  await new Promise((done) => setImmediate(done));
  return seen;
}

test("OpenAI with no key asks for it before anything is recorded", async () => {
  const seen = await click("https://api.openai.com/v1", false);
  assert.equal(seen.microphone, false);
  assert.equal(seen.settingsOpened, true);
  assert.match(seen.toasts[0], /API key/);
});

test("OpenAI with a key, or another server without one, records", async () => {
  for (const [url, key] of [["https://api.openai.com/v1", true], ["http://localhost:8000/v1", false]]) {
    const seen = await click(url, key);
    assert.equal(seen.microphone, true, url);
    assert.equal(seen.settingsOpened, false, url);
  }
});
