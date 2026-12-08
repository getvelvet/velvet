import assert from "node:assert/strict";
import { test } from "node:test";
import { classifyEmail, classifyUser, coAuthors, evaluate, maskEmail, sanitizeLabel } from "../src/cla/evaluate.ts";
import type { GhUser, PullCommit } from "../src/github.ts";

const OWNER = "0xBreadguy";
const person = (id: number, login: string): GhUser => ({ id, login, type: "User" });
const bot = (id: number, login: string): GhUser => ({ id, login, type: "Bot" });
const commit = (author: GhUser | null, message = "Change", email = "", name = ""): PullCommit => ({
  sha: "0".repeat(40),
  author,
  authorEmail: email,
  authorName: name,
  message,
});

function run(opener: GhUser | null, commits: PullCommit[], signed: number[] = [], logins: Record<string, GhUser> = {}, expected: number | null = null) {
  return evaluate({
    ownerLogin: OWNER,
    opener,
    commits,
    expectedCommitCount: expected ?? commits.length,
    signedIds: async (ids) => new Set(ids.filter((id) => signed.includes(id))),
    resolveLogin: async (login) => logins[login] ?? null,
  });
}

test("classifyUser separates the owner, infrastructure bots, agents, and people", () => {
  assert.equal(classifyUser(person(1, "0xbreadguy"), OWNER).kind, "owner", "login match is case-insensitive");
  assert.equal(classifyUser(bot(2, "dependabot[bot]"), OWNER).kind, "infra");
  assert.equal(classifyUser(bot(3, "devin-ai-integration[bot]"), OWNER).kind, "agent");
  assert.equal(classifyUser(bot(4, "Copilot"), OWNER).kind, "agent");
  assert.equal(classifyUser(person(5, "copilot"), OWNER).kind, "agent");
  assert.deepEqual(classifyUser(person(6, "ada"), OWNER), { kind: "person", id: 6, login: "ada" });
  // An account typed Bot is never the owner, whatever it is called.
  assert.equal(classifyUser(bot(7, "0xBreadguy"), OWNER).kind, "agent");
});

test("classifyEmail only trusts exact matches", () => {
  assert.equal(classifyEmail("noreply@anthropic.com", "Claude").kind, "agent");
  assert.equal(classifyEmail("NoReply@Anthropic.com ", "Claude").kind, "agent");
  assert.equal(classifyEmail("noreply@anthropic.com.evil.example", "Claude").kind, "unmapped");
  assert.equal(classifyEmail("xnoreply@anthropic.com", "Claude").kind, "unmapped");
  assert.deepEqual(classifyEmail("1001+ada@users.noreply.github.com", "Ada"), { kind: "person", id: 1001, login: "ada" });
  assert.deepEqual(classifyEmail("ada@users.noreply.github.com", "Ada"), { kind: "legacy", login: "ada" });
  assert.equal(classifyEmail("49699333+dependabot[bot]@users.noreply.github.com", "dependabot[bot]").kind, "infra");
  assert.equal(classifyEmail("1+some-agent[bot]@users.noreply.github.com", "x").kind, "agent");
  assert.equal(classifyEmail("ada@users.noreply.github.com.evil.example", "Ada").kind, "unmapped");
  assert.equal(classifyEmail("0+ada@users.noreply.github.com", "Ada").kind, "legacy", "a zero id is not an identity");
  assert.equal(classifyEmail("", "Someone").kind, "unmapped");
  assert.equal(classifyEmail("", "").kind, "unmapped");
});

test("the owner's name in a commit email does not make someone the owner", async () => {
  // Only GitHub's own account mapping or a resolved login grants the owner exemption.
  assert.equal(classifyEmail("0xBreadguy@example.com", "0xBreadguy").kind, "unmapped");
  const result = await run(person(9, "mallory"), [commit(null, "x", "0xBreadguy@example.com", "0xBreadguy")]);
  assert.equal(result.conclusion, "action_required");
});

test("coAuthors reads trailers the way git does and keeps the ones it cannot parse", () => {
  assert.deepEqual(coAuthors("Fix\n\nCo-authored-by: Ada L <ada@example.com>\r\nco-AUTHORED-by:  Claude  <noreply@anthropic.com>  "), [
    { name: "Ada L", email: "ada@example.com" },
    { name: "Claude", email: "noreply@anthropic.com" },
  ]);
  assert.deepEqual(coAuthors("Fix\n\nCo-authored-by: nobody in particular"), [{ name: "nobody in particular", email: "" }]);
  assert.deepEqual(coAuthors("Mentions Co-authored-by: in the middle of a line"), []);
  assert.deepEqual(coAuthors(""), []);
});

test("maskEmail keeps only the first character and the domain", () => {
  assert.equal(maskEmail("jane.doe@example.com"), "j***@example.com");
  assert.equal(maskEmail("no-at-sign"), "an unrecognised address");
});

test("evaluate: one decision table", async () => {
  const ada = person(1001, "ada");
  const grace = person(1002, "grace");
  const owner = person(1, OWNER);
  const devin = bot(5001, "devin[bot]");
  const dependabot = bot(49699333, "dependabot[bot]");
  const claude = "x\n\nCo-authored-by: Claude <noreply@anthropic.com>";

  const table: [string, Awaited<ReturnType<typeof run>>, "success" | "action_required"][] = [
    ["owner alone", await run(owner, [commit(owner)]), "success"],
    ["owner with an AI co-author", await run(owner, [commit(owner, claude)]), "success"],
    ["infra bot alone", await run(dependabot, [commit(dependabot)]), "success"],
    ["signed person", await run(ada, [commit(ada)], [1001]), "success"],
    ["signed person with an AI co-author", await run(ada, [commit(ada, claude)], [1001]), "success"],
    ["unsigned person", await run(ada, [commit(ada)]), "action_required"],
    ["unsigned person with an AI co-author", await run(ada, [commit(ada, claude)]), "action_required"],
    ["one of two people signed", await run(ada, [commit(ada), commit(grace)], [1001]), "action_required"],
    ["both signed", await run(ada, [commit(ada), commit(grace)], [1001, 1002]), "success"],
    ["agent alone", await run(devin, [commit(devin)]), "action_required"],
    ["agent with only AI co-authors", await run(devin, [commit(devin, claude)]), "action_required"],
    ["agent and infra bot, nobody else", await run(dependabot, [commit(devin)]), "action_required"],
    ["agent opened, signed person authored (bot opener still blocked)", await run(devin, [commit(ada)], [1001]), "action_required"],
    ["agent opened, owner authored (bot opener still blocked)", await run(devin, [commit(owner)]), "action_required"],
    ["signed person plus an unmapped author", await run(ada, [commit(ada), commit(null, "x", "m@example.com", "M")], [1001]), "action_required"],
    ["signed person plus unmapped noreply commit author (fail closed)", await run(ada, [commit(ada), commit(null, "x", "1001+ada@users.noreply.github.com", "Ada")], [1001]), "action_required"],
    ["owner plus an unmapped author", await run(owner, [commit(owner), commit(null, "x", "m@example.com", "M")]), "action_required"],
    ["no opener and no commits", await run(null, []), "action_required"],
    ["signed person, zero commits returned", await run(ada, [], [1001]), "action_required"],
    ["signed person, commit list short", await run(ada, [commit(ada)], [1001], {}, 2), "action_required"],
  ];
  for (const [label, result, expected] of table) assert.equal(result.conclusion, expected, label);
});

test("evaluate reports who is missing, de-duplicated by account id", async () => {
  const ada = person(1001, "ada");
  const renamed = person(1001, "ada-renamed");
  const result = await run(ada, [commit(ada), commit(renamed), commit(ada, "x\n\nCo-authored-by: A <1001+ada@users.noreply.github.com>")]);
  assert.deepEqual(result.unsigned, [{ id: 1001, login: "ada" }]);
  assert.equal(result.agentOnly, false);
});

test("evaluate resolves a legacy noreply login and applies the same rules to it", async () => {
  const ada = person(1001, "ada");
  const trailer = (login: string) => `x\n\nCo-authored-by: Someone <${login}@users.noreply.github.com>`;
  const unresolved = await run(ada, [commit(ada, trailer("ghost"))], [1001]);
  assert.equal(unresolved.conclusion, "action_required");
  assert.deepEqual(unresolved.unmapped, ["ghost@users.noreply.github.com"]);

  const asOwner = await run(person(7, "eve"), [commit(person(7, "eve"), trailer("0xbreadguy"))], [7], { "0xbreadguy": person(1, OWNER) });
  assert.equal(asOwner.conclusion, "success");
  assert.deepEqual(asOwner.exempt, [OWNER]);

  const asUnsigned = await run(ada, [commit(ada, trailer("grace"))], [1001], { grace: person(1002, "grace") });
  assert.deepEqual(asUnsigned.unsigned, [{ id: 1002, login: "grace" }]);
});

test("evaluate flags a bot-opened pull request even when a commit names an unsigned or signed human", async () => {
  const devin = bot(5001, "devin[bot]");
  const ada = person(1001, "ada");
  const agentOnly = await run(devin, [commit(devin)]);
  assert.equal(agentOnly.agentOnly, true);
  assert.deepEqual(agentOnly.unsigned, []);
  const withUnsignedHuman = await run(devin, [commit(ada)]);
  assert.equal(withUnsignedHuman.agentOnly, true);
  assert.deepEqual(withUnsignedHuman.unsigned, [{ id: 1001, login: "ada" }]);
  const withSignedHuman = await run(devin, [commit(ada)], [1001]);
  assert.equal(withSignedHuman.conclusion, "action_required");
  assert.equal(withSignedHuman.agentOnly, true);
});

test("D5-03: numeric GitHub noreply address for the owner is exempt as owner (case-insensitive)", async () => {
  assert.deepEqual(
    classifyEmail("123456+0xBreadguy@users.noreply.github.com", "BREAD", true, OWNER),
    { kind: "owner", login: OWNER },
  );
  assert.deepEqual(
    classifyEmail("123456+0xbreadguy@users.noreply.github.com", "BREAD", true, OWNER),
    { kind: "owner", login: OWNER },
  );
  // Zero ID is not a verified numeric ID; unmapped commit author (allowHumanNoreply=false) still fails closed.
  assert.deepEqual(classifyEmail("0+0xBreadguy@users.noreply.github.com", "BREAD", true, OWNER), { kind: "legacy", login: "0xbreadguy" });
  assert.equal(classifyEmail("123456+0xBreadguy@users.noreply.github.com", "BREAD", false, OWNER).kind, "unmapped");

  const ada = person(1001, "ada");
  const trailer = "Fix\n\nCo-authored-by: BREAD <123456+0xBreadguy@users.noreply.github.com>";
  const res = await run(ada, [commit(ada, trailer)], [1001]);
  assert.equal(res.conclusion, "success");
  assert.deepEqual(res.unsigned, []);
  assert.deepEqual(res.exempt, [OWNER]);
});

test("D5-02: untrusted author names and malformed email domains are sanitized before reaching public output", () => {
  assert.equal(maskEmail("a@evil`[click](https://phish.test)`"), "an unrecognised address");
  assert.equal(maskEmail("[x]@example.com"), "****@example.com");
  const clean = sanitizeLabel("[Click](https://evil.test) ![](https://t.test/x) <img src=x> @0xBreadguy `code`\nnext");
  assert.ok(!/[`<>[\]()!@\n\r]/.test(clean));
  const ai = classifyEmail("noreply@anthropic.com", "[Phish](https://evil.test) @0xBreadguy `x`");
  assert.equal(ai.kind, "agent");
  if (ai.kind === "agent") assert.ok(!/[`<>[\]()!@]/.test(ai.label));
});
