import assert from "node:assert/strict";
import { readFileSync } from "node:fs";
import { test } from "node:test";

test("Live Preview accepts both loopback host names in dev and production", () => {
  const { app } = JSON.parse(readFileSync(new URL("../src-tauri/tauri.conf.json", import.meta.url), "utf8"));
  for (const policy of [app.security.csp, app.security.devCsp]) {
    const directives = new Map(policy.split(";").map((entry) => {
      const [name, ...sources] = entry.trim().split(/\s+/);
      return [name, sources];
    }));
    for (const host of ["127.0.0.1", "localhost"]) {
      for (const directive of ["connect-src", "img-src", "media-src"]) {
        assert.ok(directives.get(directive).includes(`http://${host}:*`), `${directive} must allow ${host}`);
      }
      assert.ok(directives.get("connect-src").includes(`ws://${host}:*`));
    }
  }
});
