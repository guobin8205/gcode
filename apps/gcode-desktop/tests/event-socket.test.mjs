import assert from "node:assert/strict";
import { test } from "node:test";
import { connectEventSocket } from "../src/api.ts";

test("WebSocket authenticates, backs off, and cancels retries on cleanup", async (t) => {
  const sockets = [];
  const timers = new Map();
  let nextTimer = 0;
  let connectPromiseResolve;
  const firstConnection = new Promise((resolve) => { connectPromiseResolve = resolve; });
  class FakeSocket {
    constructor(url) {
      this.url = url;
      sockets.push(this);
      connectPromiseResolve();
    }
    close() { this.onclose?.(); }
  }
  t.mock.method(Math, "random", () => 0);
  const oldSocket = globalThis.WebSocket;
  globalThis.WebSocket = FakeSocket;
  globalThis.window = {
    __TAURI_INTERNALS__: {
      invoke: async () => ({ url: "http://127.0.0.1:18420", token: "test-token" }),
    },
    setTimeout(fn, delay) {
      const id = ++nextTimer;
      timers.set(id, { fn, delay });
      return id;
    },
    clearTimeout(id) { timers.delete(id); },
  };
  t.after(() => {
    delete globalThis.window;
    globalThis.WebSocket = oldSocket;
  });

  const notifications = [];
  const statuses = [];
  const disconnect = connectEventSocket((event) => notifications.push(event), (status) => statuses.push(status));
  await firstConnection;
  const first = sockets[0];
  assert.equal(first.url.pathname, "/ws");
  assert.equal(first.url.searchParams.get("access_token"), "test-token");
  first.onopen();
  first.onmessage({ data: "invalid frame" });
  first.onmessage({ data: '{"type":"task_finished"}' });
  assert.deepEqual(notifications, [{ type: "task_finished" }]);

  first.onclose();
  const retry = timers.get(1);
  assert.equal(retry.delay, 750);
  timers.delete(1);
  retry.fn();
  await new Promise((resolve) => setImmediate(resolve));
  assert.equal(sockets.length, 2);
  sockets[1].onclose();
  assert.equal(timers.get(2).delay, 1500);
  assert.deepEqual(statuses, [true, false, false]);
  disconnect();
  assert.equal(timers.size, 0);
});
