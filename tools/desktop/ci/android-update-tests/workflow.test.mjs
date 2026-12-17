// Run the actual release predicates with GitHub's expression implementation.
import assert from "node:assert/strict";
import { spawnSync } from "node:child_process";
import { mkdtempSync, readFileSync, rmSync, writeFileSync } from "node:fs";
import { tmpdir } from "node:os";
import { join } from "node:path";
import test from "node:test";
import { data, Evaluator, Lexer, Parser } from "@actions/expressions";
import { truthy } from "@actions/expressions/result";
import { parse } from "yaml";

const { jobs } = parse(readFileSync(new URL("../../../../.github/workflows/release.yml", import.meta.url), "utf8"));

test("the shared release counter accepts padded decimal offsets and rejects overflow", t => {
  const directory = mkdtempSync(join(tmpdir(), "release-counter-"));
  t.after(() => rmSync(directory, { recursive: true, force: true }));
  const script = jobs.prepare.steps.find(step => step.id === "resolve").run;
  for (const [offset, expected] of [
    ["0", 1], ["0100", 101], ["008", 9], ["00065534", 65535],
    ["065535", null], ["18446744073709551617", null], ["-1", null], ["1x", null],
  ]) {
    const output = join(directory, "output");
    rmSync(output, { force: true });
    const result = spawnSync("bash", ["-e", "-c", script], {
      cwd: directory, encoding: "utf8",
      env: {
        PATH: process.env.PATH, EVENT: "push", REHEARSAL: "false",
        BUILD_OFFSET: offset, RUN_NUMBER: "1",
        GITHUB_OUTPUT: output, GITHUB_STEP_SUMMARY: join(directory, "summary"),
      },
    });
    if (result.error) throw result.error;
    if (expected === null) {
      assert.equal(result.status, 1, offset);
      assert.throws(() => readFileSync(output), { code: "ENOENT" });
    } else {
      assert.equal(result.status, 0, result.stderr);
      assert.equal(readFileSync(output, "utf8").match(/^build_number=(.*)$/m)?.[1], String(expected), offset);
    }
  }
});

test("manual versions must round-trip through Windows file versions", t => {
  const directory = mkdtempSync(join(tmpdir(), "release-version-"));
  t.after(() => rmSync(directory, { recursive: true, force: true }));
  const script = jobs.prepare.steps.find(step => step.id === "resolve").run;
  for (const channel of ["dev", "stable"]) {
    for (const [input, expected] of [
      ["v0.6.0", "0.6.0"], ["1.0.65535", "1.0.65535"], ["65535.65535.0", "65535.65535.0"],
      ["00.7.1", null], ["0.07.1", null], ["1.0.01", null],
      ["65536.0.0", null], ["0.65536.1", null], ["1.0.65536", null],
      ["1.0.18446744073709551617", null], ["1.2.3-rc", null], ["1.2.3\n", null],
      ["0.5.21", channel === "dev" ? "0.5.21" : null],
    ]) {
      const output = join(directory, "output");
      rmSync(output, { force: true });
      const result = spawnSync("bash", ["-e", "-c", script], {
        cwd: directory, encoding: "utf8",
        env: {
          PATH: process.env.PATH, EVENT: "workflow_dispatch", CHANNEL: channel, VERSION: input,
          REHEARSAL: String(channel === "stable"), REF_TYPE: "branch", REF_NAME: "main",
          BUILD_OFFSET: "0", RUN_NUMBER: "1", GITHUB_OUTPUT: output,
          GITHUB_STEP_SUMMARY: join(directory, "summary"),
        },
      });
      if (result.error) throw result.error;
      if (expected === null) {
        assert.equal(result.status, 1, channel + " " + input);
        assert.throws(() => readFileSync(output), { code: "ENOENT" });
      } else {
        assert.equal(result.status, 0, result.stderr);
        assert.equal(readFileSync(output, "utf8").match(/^version=(.*)$/m)?.[1], expected);
      }
    }
  }
});

function values() {
  const needs = Object.fromEntries(jobs["release-files"].needs.map(name => [name, { result: "success" }]));
  needs.prepare.outputs = { channel: "stable", publish: "true" };
  return { needs, inputs: { channel: "stable", publish_mobile: true }, vars: { ANDROID_APK_SIGNER_SHA256: "ab".repeat(32) } };
}

function expressionSource(job) {
  assert.equal(typeof jobs[job].if, "string", `${job} must declare an explicit if predicate`);
  return jobs[job].if.trim().replace(/^\$\{\{\s*/, "").replace(/\s*\}\}$/, "");
}

function enabled(job, context, cancelled = false) {
  const functions = [{ name: "cancelled", minArgs: 0, maxArgs: 0, call: () => new data.BooleanData(cancelled) }];
  const expression = new Parser(new Lexer(expressionSource(job)).lex().tokens, Object.keys(context), functions).parse();
  return truthy(new Evaluator(expression, JSON.parse(JSON.stringify(context), data.reviver),
    new Map(functions.map(fn => [fn.name, fn]))).evaluate());
}

test("APK signing requires stable approval and a pin; release publication tolerates only optional APK absence", () => {
  assert.equal(enabled("android-apk", values()), true);
  assert.equal(jobs["android-apk"].environment, "desktop-release-stable");
  for (const approval of ["", "skipped", "failure", "cancelled"]) {
    const context = values();
    context.needs.approve.result = approval;
    assert.equal(enabled("android-apk", context), false, `approval ${approval}`);
    assert.equal(enabled("release-files", context), false, `publication approval ${approval}`);
  }
  for (const channel of ["dev", "site", ""]) {
    const context = values();
    context.needs.prepare.outputs.channel = channel;
    context.inputs.channel = channel;
    assert.equal(enabled("android-apk", context), false, channel);
    assert.equal(enabled("release-files", context), false, channel);
  }
  const noPin = values();
  noPin.vars = {};
  assert.equal(enabled("android-apk", noPin), false);
  noPin.needs["android-apk"].result = "skipped";
  assert.equal(enabled("release-files", noPin), true, "Historical releases without APK remain publishable");
  const desktopHotfix = values();
  desktopHotfix.inputs.publish_mobile = false;
  assert.equal(enabled("android-apk", desktopHotfix), false, "Desktop-only hotfixes skip APK publishing");
  desktopHotfix.needs["android-apk"].result = "skipped";
  assert.equal(enabled("release-files", desktopHotfix), true, "Desktop-only hotfixes remain publishable");
  for (const result of ["success", "skipped", "failure", "cancelled", ""]) {
    const context = values();
    context.needs["android-apk"].result = result;
    assert.equal(enabled("release-files", context), ["success", "skipped"].includes(result), result);
  }
  for (const dependency of jobs["release-files"].needs.filter(name => name !== "android-apk")) {
    for (const result of ["failure", "skipped", "cancelled"]) {
      const context = values();
      context.needs[dependency].result = result;
      assert.equal(enabled("release-files", context), false, `${dependency} ${result}`);
    }
  }
  const unpublished = values();
  unpublished.needs.prepare.outputs.publish = "false";
  assert.equal(enabled("release-files", unpublished), false);
  for (const job of ["android-apk", "release-files"]) assert.equal(enabled(job, values(), true), false, job);
});

test("stable releases and rehearsals check the website's download plan before publication", () => {
  const job = jobs["release-files"];
  const collect = job.steps.findIndex(step => step.name === "Collect");
  const plan = job.steps.findIndex(step => step.run?.includes("upload-downloads.sh"));
  const sums = job.steps.findIndex(step => step.name === "SHA256SUMS");
  assert.ok(collect >= 0 && collect < plan && plan < sums, "check collected files before sealing the release");
  const step = job.steps[plan];
  assert.equal(step.run.trim(), "tools/desktop/ci/upload-downloads.sh --plan release");
  assert.equal(step.if, undefined);
  assert.equal(step["continue-on-error"], undefined);
  const env = { ...job.env, ...step.env };
  for (const key of ["VERSION", "BUILD", "CHANNEL"]) {
    assert.ok(env[key], key);
    assert.equal(env[key], jobs["downloads-deploy"].env[key]);
    assert.equal(env[key], jobs["downloads-check"].env[key]);
  }
  for (const channel of ["stable", "dev", "site", ""]) {
    for (const rehearsal of [false, true]) {
      const context = values();
      context.inputs = { channel, rehearsal };
      assert.equal(enabled("release-files", context), channel === "stable");
    }
  }
});

function transitiveDependencies(job, seen = new Set()) {
  const raw = jobs[job].needs ?? [];
  const direct = Array.isArray(raw) ? raw : [raw];
  for (const dep of direct) {
    if (!seen.has(dep)) {
      seen.add(dep);
      transitiveDependencies(dep, seen);
    }
  }
  return seen;
}

test("only the current website APK and its metadata enter the artifact", () => {
  const output = jobs["android-apk"].steps.find(step => step.with?.name === "android-apk");
  const env = { PPVPN_VERSION: "0.7.12", PPVPN_BUILD_NUMBER: "311" };
  const context = JSON.parse(JSON.stringify({ env }), data.reviver);
  const paths = output.with.path.trim().replace(/\$\{\{([^}]+)\}\}/g, (_, source) => {
    const expression = new Parser(new Lexer(source.trim()).lex().tokens, ["env"], []).parse();
    return new Evaluator(expression, context).evaluate().value;
  });
  assert.deepEqual(paths.split("\n").sort(), [
    "dist/android/PPVPN-0.7.12-311-android.apk",
    "dist/android/release-meta-android-apk.json",
  ]);
});

function runsInActions(job, context, cancelled = false) {
  // GitHub Actions injects `success() && (...)` whenever `if:` is omitted or
  // calls no status check function; `success()` is false when any direct or
  // transitive dependency was skipped.
  if (!jobs[job].if) {
    if (cancelled) return false;
    return [...transitiveDependencies(job)].every(dep => context.needs[dep]?.result === "success");
  }
  const src = expressionSource(job);
  const callsStatusFn = /\b(always|cancelled|failure|success)\s*\(/.test(src);
  if (!callsStatusFn) {
    if (cancelled) return false;
    if (![...transitiveDependencies(job)].every(dep => context.needs[dep]?.result === "success")) {
      return false;
    }
  }
  return enabled(job, context, cancelled);
}

test("downstream release, download, and site jobs run when optional ancestors are skipped", () => {
  for (const job of ["release-files", "publish", "downloads-deploy", "downloads-check", "site", "site-deploy", "site-check"]) {
    assert.match(expressionSource(job), /\bcancelled\s*\(/, `${job} must guard against implicit success() skipping`);
  }

  function evaluatePipeline({ channel = "stable", publishMobile = false, rehearsal = false, hasPin = true } = {}) {
    const context = values();
    context.inputs = { channel, publish_mobile: publishMobile, rehearsal };
    context.vars = hasPin ? { ANDROID_APK_SIGNER_SHA256: "ab".repeat(32) } : {};
    context.needs.prepare.outputs = {
      channel: channel === "stable" || channel === "dev" ? channel : "",
      publish: channel === "stable" ? "true" : "false",
    };
    if (channel === "site") {
      for (const dep of ["windows", "macos", "cli-linux", "cli-macos"]) {
        context.needs[dep] = { result: "skipped" };
      }
    }
    for (const job of ["android-apk", "release-files", "publish", "downloads-deploy", "downloads-check", "site", "site-deploy", "site-check"]) {
      const ran = runsInActions(job, context);
      context.needs[job] = { result: ran ? "success" : "skipped" };
    }
    return Object.fromEntries(
      ["android-apk", "release-files", "publish", "downloads-deploy", "downloads-check", "site", "site-deploy", "site-check"]
        .map(job => [job, context.needs[job].result]),
    );
  }

  assert.deepEqual(evaluatePipeline({ channel: "stable", publishMobile: false, rehearsal: false }), {
    "android-apk": "skipped",
    "release-files": "success",
    publish: "success",
    "downloads-deploy": "success",
    "downloads-check": "skipped",
    site: "success",
    "site-deploy": "success",
    "site-check": "skipped",
  });

  assert.deepEqual(evaluatePipeline({ channel: "stable", publishMobile: true, hasPin: false, rehearsal: false }), {
    "android-apk": "skipped",
    "release-files": "success",
    publish: "success",
    "downloads-deploy": "success",
    "downloads-check": "skipped",
    site: "success",
    "site-deploy": "success",
    "site-check": "skipped",
  });

  assert.deepEqual(evaluatePipeline({ channel: "stable", publishMobile: false, rehearsal: true }), {
    "android-apk": "skipped",
    "release-files": "success",
    publish: "success",
    "downloads-deploy": "skipped",
    "downloads-check": "success",
    site: "success",
    "site-deploy": "skipped",
    "site-check": "success",
  });

  assert.deepEqual(evaluatePipeline({ channel: "site", rehearsal: false }), {
    "android-apk": "skipped",
    "release-files": "skipped",
    publish: "skipped",
    "downloads-deploy": "skipped",
    "downloads-check": "skipped",
    site: "success",
    "site-deploy": "success",
    "site-check": "skipped",
  });

  const base = values();
  base.inputs = { channel: "stable", publish_mobile: false, rehearsal: false };
  base.needs["android-apk"] = { result: "skipped" };
  base.needs["release-files"] = { result: "success" };
  base.needs.publish = { result: "success" };
  base.needs.site = { result: "success" };
  assert.equal(runsInActions("publish", base), true);

  for (const dep of ["prepare", "approve", "release-files"]) {
    for (const bad of ["failure", "skipped", "cancelled", ""]) {
      const ctx = structuredClone(base);
      ctx.needs[dep].result = bad;
      assert.equal(runsInActions("publish", ctx), false, `publish must refuse ${dep}=${bad}`);
    }
  }
  const notPublished = structuredClone(base);
  notPublished.needs.prepare.outputs.publish = "false";
  assert.equal(runsInActions("publish", notPublished), false);

  for (const job of ["publish", "downloads-deploy", "site", "site-deploy"]) {
    assert.equal(runsInActions(job, base, true), false, `${job} must stop on cancellation`);
  }
});

test("Linux GUI packaging jobs are retired while cli-linux archives remain required", () => {
  for (const retired of ["linux", "linux-smoke", "linux-repo"]) {
    assert.equal(jobs[retired], undefined, `${retired} must not exist in release.yml`);
    assert.equal(jobs["release-files"].needs.includes(retired), false, `release-files must not depend on ${retired}`);
  }
  assert.ok(jobs["cli-linux"], "cli-linux must remain in release.yml");
  assert.equal(jobs["release-files"].needs.includes("cli-linux"), true, "release-files must require cli-linux");
  const targets = jobs["cli-linux"].strategy.matrix.include.map(entry => entry.target);
  assert.deepEqual(targets, ["x86_64-unknown-linux-musl", "aarch64-unknown-linux-musl"]);
});

test("only a deliberate stable rollback enables deployment downgrades", () => {
  for (const job of ["site-deploy", "site-check", "downloads-deploy", "downloads-check"]) {
    const source = jobs[job].env.ALLOW_DOWNGRADE.replace(/^\$\{\{\s*/, "").replace(/\s*\}\}$/, "");
    const expression = new Parser(new Lexer(source).lex().tokens, ["inputs"], []).parse();
    for (const channel of ["site", "stable"]) {
      for (const allow_downgrade of [false, true]) {
        const context = JSON.parse(JSON.stringify({ inputs: { channel, allow_downgrade } }), data.reviver);
        assert.equal(truthy(new Evaluator(expression, context).evaluate()),
          channel === "stable" && allow_downgrade, job);
      }
    }
  }
});

test("site rebuild requires the highest stable version across a complete release listing", t => {
  const directory = mkdtempSync(join(tmpdir(), "site-releases-"));
  t.after(() => rmSync(directory, { recursive: true, force: true }));
  const step = jobs.site.steps.find(step => step.name === "The stable releases, newest first");
  const script = step.run;
  // Run the workflow's actual jq filter on the requested range of releases.
  writeFileSync(join(directory, "gh"), `#!/bin/bash
set -eu
limit=100
while [ "$#" -gt 0 ]; do
  case "$1" in
    --limit) shift; limit="$1" ;;
    --paginate) limit=1000 ;;
    --jq) shift; query="$1" ;;
  esac
  shift
done
jq -r --argjson limit "$limit" ".[:\\$limit] | ($query)" releases.json
[ "$FAIL" = false ]
`, { mode: 0o755 });
  function select(releases, fail = false, channel = "site", allow_downgrade = false, tag = "") {
    const values = { inputs: { channel, allow_downgrade }, needs: { prepare: { outputs: { tag } } } };
    const context = JSON.parse(JSON.stringify(values), data.reviver);
    const env = {};
    for (const [key, expr] of Object.entries(step.env || {})) {
      const tokens = new Lexer(expr.slice(3, -2).trim()).lex().tokens;
      const parsed = new Parser(tokens, ["inputs", "needs"], []).parse();
      env[key] = String(new Evaluator(parsed, context).evaluate().value);
    }
    rmSync(join(directory, "tags"), { force: true });
    writeFileSync(join(directory, "releases.json"), JSON.stringify(releases));
    const result = spawnSync("bash", ["-e", "-c", script], {
      cwd: directory, encoding: "utf8",
      env: {
        ...env, PATH: directory + ":" + process.env.PATH, FAIL: String(fail),
        GITHUB_REPOSITORY: "test/test", SITE_BASE: "https://site.example.com",
      },
    });
    if (result.error) throw result.error;
    return result;
  }
  const ignored = [
    { tag_name: "v0.5.21" }, { tag_name: "v2.0.0-rc" },
    { tag_name: "v3.0.0", draft: true }, { tag_name: "v4.0.0", prerelease: true },
  ];
  const releases = [
    { tag_name: "v0.9.2" }, ...ignored,
    ...Array.from({ length: 195 }, (_, i) => ({ tag_name: "v1.2." + i, draft: true })),
    { tag_name: "v0.10.1" },
  ];
  const result = select(releases);
  assert.equal(result.status, 0, result.stderr);
  assert.equal(readFileSync(join(directory, "tags"), "utf8"), "v0.10.1\n");
  assert.notEqual(select(ignored).status, 0);
  const nextMajor = select([{ tag_name: "v1.0.0" }, { tag_name: "v0.12.3" }]);
  assert.equal(nextMajor.status, 0, nextMajor.stderr);
  assert.equal(readFileSync(join(directory, "tags"), "utf8"), "v1.0.0\n");
  assert.notEqual(select(releases.slice(0, 1), true).status, 0);
  // A deliberate stable rollback and the matching website download job
  // use the approved tag. A site-only rebuild still picks the highest one.
  for (const [channel, allow, expected] of [
    ["stable", true, "v0.9.2"], ["stable", false, "v0.10.1"], ["site", true, "v0.10.1"],
  ]) {
    const result = select(releases, false, channel, allow, "v0.9.2");
    assert.equal(result.status, 0, result.stderr);
    assert.equal(readFileSync(join(directory, "tags"), "utf8"), expected + "\n");
  }
  for (const tag of ["", "v0.5.21", "v0.8.8", "v2.0.0-rc", "v3.0.0", "v4.0.0"]) {
    assert.notEqual(select(releases, false, "stable", true, tag).status, 0, tag);
  }
});
