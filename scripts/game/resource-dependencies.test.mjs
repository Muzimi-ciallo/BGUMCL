import assert from "node:assert/strict";
import test from "node:test";
import { applyInstalledDependencyFiles } from "../../src/utils/installed-dependencies.ts";
import { requiredDependencyBatch } from "../../src/utils/resource-dependencies.ts";
import { resolveRequiredDependencies as resolve } from "../../src/utils/resource-dependencies.ts";

const sha = (s) => Buffer.from(s).toString("hex").padEnd(40, "0").slice(0, 40);
const dep = (id, versionId, relation = "required") => ({
  resourceId: id,
  versionId,
  relation,
});
const file = (id, versionId, dependencies = [], extra = {}) => ({
  resourceId: id,
  versionId,
  name: versionId,
  fileName: versionId + ".jar",
  fileDate: "2026-01-01",
  loader: "Forge",
  downloads: 0,
  releaseType: "release",
  sha1: sha(versionId),
  downloadUrl: "https://mods.invalid/" + versionId + ".jar",
  primary: true,
  dependencies,
  ...extra,
});
const pack = (items, name = "1.20.1") => ({ name, items });
function fixture(rootDeps, entries, change = {}) {
  const root = file("base", "base-current", rootDeps);
  const calls = [];
  const all = Object.values(entries).filter(Array.isArray).flat();
  return {
    calls,
    run: () =>
      resolve(
        {
          resource: { id: "base", name: "Base", type: "mod" },
          file: root,
          gameVersion: "1.20.1",
          loader: "Forge",
          source: "Modrinth",
          ...change,
        },
        {
          packs: async (id, pin) => {
            calls.push("files:" + id + ":" + (pin ?? ""));
            if (pin)
              return all
                .map((p) => ({
                  ...p,
                  items: p.items.filter((x) => x.versionId === pin),
                }))
                .filter((p) => p.items.length);
            if (entries[id] instanceof Error) throw entries[id];
            return entries[id] || [];
          },
          project: async (id) => ({ id, name: id, type: "mod" }),
        }
      ),
  };
}
test("required closure: diamond + cycle; independent optional, embedded and incompatible edges excluded", async () => {
  const { run, calls } = fixture(
    [
      dep("a"),
      dep("b"),
      dep("opt", undefined, "optional"),
      dep("embedded", undefined, "embedded"),
      dep("conflicting", undefined, "incompatible"),
    ],
    {
      a: [pack([file("a", "a1", [dep("c")])])],
      b: [pack([file("b", "b1", [dep("c")])])],
      c: [pack([file("c", "c1", [dep("base")])])],
    }
  );
  const plan = await run();
  assert.equal(plan.complete, true);
  assert.deepEqual(
    plan.rows.map((r) => r.resourceId),
    ["c", "a", "b"]
  );
  assert.deepEqual(plan.rows[0].requiredBy, ["a", "b"]);
  assert.deepEqual(calls, ["files:a:", "files:b:", "files:c:"]);
});
test("later cross-branch pin revises earlier generic choice and drops unreachable transitive dependencies", async () => {
  const { run } = fixture([dep("a"), dep("b")], {
    a: [
      pack([
        file("a", "new", [dep("stale")], { fileDate: "2026-10-01" }),
        file("a", "old", [dep("chosen")]),
      ]),
    ],
    b: [pack([file("b", "b1", [dep("a", "old")])])],
    chosen: [pack([file("chosen", "c1")])],
    stale: new Error("unreachable in final graph"),
  });
  const plan = await run();
  assert.equal(plan.complete, true);
  assert.deepEqual(
    plan.rows.map((r) => r.file.versionId),
    ["c1", "old", "b1"]
  );
});
test("version-only edges collapse into the same project, preserve primary URL/hash, accept real multi-loader support", async () => {
  const expected = file("x", "pin", [], {
    loader: "Fabric",
    loaders: ["Forge", "Fabric"],
    fileName: "both.jar",
    sha1: sha("main"),
  });
  const docs = {
    ...expected,
    primary: false,
    fileName: "docs.jar",
    sha1: sha("docs"),
  };
  const { run } = fixture([dep("", "pin"), dep("x")], {
    x: [pack([docs, expected])],
  });
  const plan = await run();
  assert.equal(plan.complete, true);
  assert.equal(plan.rows.length, 1);
  assert.strictEqual(plan.rows[0].file, expected);
});
test("pinned-only fetch may have no local match; never substitute another MC, loader, project or pin", async () => {
  for (const x of [
    [pack([file("x", "pin")], "1.20.2"), pack([file("x", "different")])],
    [
      pack([
        file("x", "pin", [], { loader: "NeoForge" }),
        file("x", "different"),
      ]),
    ],
    [pack([file("other", "pin"), file("x", "different")])],
  ]) {
    const p = await fixture([dep("x", "pin")], { x }).run();
    assert.equal(p.complete, false);
    assert.equal(p.rows[0].status, "unresolved");
    assert.match(p.rows[0].reason, /指定版本 pin/);
  }
});
test("explicitly conflicting pins, including a dependency back to another root version, block download", async () => {
  const p = await fixture([dep("a", "a1"), dep("a", "a2")], {
    a: [pack([file("a", "a1"), file("a", "a2")])],
  }).run();
  assert.equal(p.complete, false);
  assert.match(p.rows[0].reason, /互不兼容/);
  const q = await fixture([dep("a")], {
    a: [pack([file("a", "a1", [dep("base", "base-old")])])],
  }).run();
  assert.equal(q.complete, false);
  assert.match(q.rows.at(-1).reason, /主模组/);
});
test("no compatible file, unknown loader, unchecked SHA, multiple primary jars and request failure are explicit", async () => {
  const broken = {
    x: [pack([file("x", "x1", [], { sha1: "" })])],
    bad: new Error("offline"),
    ambiguous: [
      pack([
        file("ambiguous", "m"),
        file("ambiguous", "m", [], { fileName: "m-alt.jar" }),
      ]),
    ],
  };
  const p = await fixture(
    [
      dep("x"),
      dep("bad"),
      dep("ambiguous"),
      { resourceId: "", relation: "required", fileName: "manual.jar" },
    ],
    broken
  ).run();
  assert.equal(p.complete, false);
  assert.deepEqual(
    p.rows.map((r) => r.status),
    Array(4).fill("unresolved")
  );
  assert.match(p.rows[0].reason, /SHA-1/);
  assert.equal(p.rows[1].reason, "offline");
  assert.match(p.rows[2].reason, /多个主文件/);
  assert.ok(p.rows.some((r) => r.resourceId.includes("manual.jar")));
  const b = fixture([dep("x")], broken, { loader: "All" });
  assert.equal((await b.run()).complete, false);
  assert.deepEqual(b.calls, []);
});
test("CurseForge numeric project/file identifiers: prefer a verified installed compatible release, do not guess version from display name", async () => {
  const old = file("123", "8"),
    latest = file("123", "9", [], { fileDate: "2026-12-20" }),
    fabric = file("123", "10", [], { loader: "Fabric" });
  const p = await fixture(
    [dep("123")],
    { 123: [pack([latest, fabric, old])] },
    { source: "CurseForge", installedSha1: new Set([old.sha1]) }
  ).run();
  assert.equal(p.complete, true);
  assert.equal(p.rows[0].status, "installed");
  assert.strictEqual(p.rows[0].file, old);
});
test("aborted requests never produce a ready plan", async () => {
  const ctl = new AbortController();
  ctl.abort();
  const x = fixture([dep("a")], {}, { signal: ctl.signal });
  await assert.rejects(x.run(), { name: "AbortError" });
  assert.deepEqual(x.calls, []);
});

test("an installed different version conflicts with a pin and is never overwritten", async () => {
  const installed = file("x", "old"),
    pinned = file("x", "pinned");
  const p = await fixture(
    [dep("x", "pinned")],
    { x: [pack([installed, pinned])] },
    { installedSha1: new Set([installed.sha1]) }
  ).run();
  assert.equal(p.complete, false);
  assert.equal(p.rows[0].file, undefined);
  assert.match(p.rows[0].reason, /已有此项目的其他版本/);
});
test("all cached lookup failures remain visible even when another dependency succeeds", async () => {
  const p = await fixture([dep("good"), dep("bad")], {
    good: [pack([file("good", "ok")])],
    bad: new Error("HTTP 503"),
  }).run();
  assert.equal(p.complete, false);
  assert.equal(p.rows[0].status, "ready");
  assert.equal(p.rows[1].reason, "HTTP 503");
});

test("bulk action gate: installed SHA is skipped; different content at destination blocks the entire batch", async () => {
  const left = file("x", "x1"),
    right = file("y", "y1"),
    existing = { fileName: "renamed.jar", sha1: left.sha1, enabled: true };
  const plan = await fixture([dep("x"), dep("y")], {
    x: [pack([left])],
    y: [pack([right])],
  }).run();
  assert.deepEqual(
    requiredDependencyBatch(plan).map((r) => r.resourceId),
    ["x", "y"]
  );
  const partial = applyInstalledDependencyFiles(plan, [existing]);
  assert.deepEqual(
    partial.rows.map((row) => row.status),
    ["installed", "ready"]
  );
  assert.deepEqual(
    requiredDependencyBatch(partial).map((r) => r.resourceId),
    ["y"]
  );
  const collision = applyInstalledDependencyFiles(plan, [
    existing,
    { fileName: right.fileName, sha1: sha("different"), enabled: true },
  ]);
  assert.equal(collision.complete, false);
  assert.equal(collision.rows[1].status, "unresolved");
  assert.equal(requiredDependencyBatch(collision), null);
  const disabled = applyInstalledDependencyFiles(plan, [
    {
      fileName: right.fileName + ".disabled",
      sha1: right.sha1,
      enabled: false,
    },
  ]);
  assert.equal(disabled.rows[1].status, "unresolved");
  assert.equal(requiredDependencyBatch(disabled), null);
  const done = applyInstalledDependencyFiles(plan, [
    existing,
    { fileName: right.fileName, sha1: right.sha1, enabled: true },
  ]);
  assert.deepEqual(requiredDependencyBatch(done), []);
  assert.equal(requiredDependencyBatch(null), null);
});
test("bulk action gate never submits partial files after an API, pin or loader mismatch", async () => {
  const y = file("y", "yy");
  for (const [constraint, metadata] of [
    [dep("x"), new Error("could not load B")],
    [dep("x", "pinned"), [pack([file("x", "other")])]],
    [dep("x"), [pack([file("x", "xx", [], { loader: "NeoForge" })])]],
    [dep("x"), [pack([file("x", "xx")], "1.20.2")]],
  ]) {
    const plan = await fixture([dep("y"), constraint], {
      x: metadata,
      y: [pack([y])],
    }).run();
    assert.equal(plan.rows[0].status, "ready");
    assert.equal(plan.complete, false);
    assert.equal(requiredDependencyBatch(plan), null);
  }
});
