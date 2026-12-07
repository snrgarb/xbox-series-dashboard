// Runs the page script (argv[2]: the script's text file, written by tests/scripts.rs from discord_web::direct_script())
// in a vm context against the made-up Discord of crates/standin/js/fake_discord.js (argv[3]), as a page would run it:
// a minimal window, history and chrome.webview.postMessage, no network. Drives store changes and asserts what was
// posted. Exit code 0 when every check holds; each check says ok or FAIL.
"use strict";
const fs = require("fs");
const vm = require("vm");
const assert = require("assert");

const script = fs.readFileSync(process.argv[2], "utf8");
const { installFakeDiscord } = require(process.argv[3]);

const FAST = { poll: 5, settle: 2, cap: 400, coalesce: 20, tries: 3, gap: 10, slow: 40, actPoll: 5, readyCap: 300, actCap: 900, readCap: 150, doneCap: 200, voiceWindow: 60, joinCap: 700, buttonCap: 60, signCap: 80, ackCap: 100 };
const sleep = (ms) => new Promise((r) => setTimeout(r, ms));
// Poll for a result that should arrive rather than assuming a fixed sleep was long enough: a loaded CI runner can take
// far longer than any pause we could pick. Fails with `what` when the bound runs out.
async function waitFor(what, predicate, timeoutMs) {
  const cap = timeoutMs || 5000;
  const start = Date.now();
  for (;;) {
    let v;
    try { v = predicate(); } catch (e) { throw new Error("while waiting for " + what + ": " + (e && e.stack || e)); }
    if (v) return v;
    if (Date.now() - start >= cap) throw new Error("timed out after " + cap + " ms waiting for " + what);
    await sleep(10);
  }
}

function page(opts, options) {
  const posts = [];
  const routes = [];
  const listeners = {};
  const win = {
    location: { pathname: "/channels/@me" },
    history: {
      state: null,
      pushState(state, _t, path) { win.location.pathname = path; routes.push(path); },
    },
    chrome: { webview: { postMessage: (o) => posts.push(JSON.parse(JSON.stringify(o))) } },
    addEventListener(type, f) { (listeners[type] = listeners[type] || []).push(f); },
    dispatchEvent(e) { for (const f of listeners[e.type] || []) f(e); },
    PopStateEvent: class { constructor(type, init) { this.type = type; Object.assign(this, init); } },
    __xsdDirectOptions: Object.assign({}, FAST, options || {}),
    setTimeout, clearTimeout, setInterval, clearInterval, console, Promise, BigInt, JSON, Date, Symbol, Object, Array, Set, Map,
  };
  win.window = win;
  win.top = win;
  // The page script has no network: nothing to call.
  const ctx = vm.createContext(win);
  const world = installFakeDiscord(win, opts);
  world.slowMs = 120;
  win.document = world.fakeDocument();
  const run = () => vm.runInContext(script, ctx);
  return { win, ctx, posts, routes, world, run, last: (k) => [...posts].reverse().find((p) => p.k === k), all: (k) => posts.filter((p) => p.k === k) };
}

let failed = 0;
async function check(name, fn) {
  try {
    await fn();
    console.log("ok " + name);
  } catch (e) {
    failed++;
    console.log("FAIL " + name + ": " + (e && e.stack || e));
  }
}

const ME = "300000000000000099";
// The host's half of a send: waits for the page to say it is typing, then types and presses Enter as trusted input would.
async function sendText(p, op, text) {
  const taken = p.win.__xsdDirect.send(Object.assign({ seq: 1 }, op, { text }));
  if (!taken) return false;
  const seq = op.seq || 1;
  const typed = () => p.posts.find((x) => x.k === "act" && x.stage === "typing" && x.seq === seq);
  for (let i = 0; i < 200 && !typed(); i++) await sleep(5);
  const typing = typed();
  if (typing) { p.world.type(text); p.world.enter(); }
  return typing || null;
}
const acts = (p, seq) => p.posts.filter((x) => x.k === "act" && (seq === undefined || x.seq === seq));
const stages = (p, seq) => acts(p, seq).map((x) => x.stage);
const F1 = "100000000000000001", F2 = "100000000000000002", GROUP = "100000000000000010", NAMED = "100000000000000011";

(async () => {
  await check("the stores are found, the DM list is read in Discord's order", async () => {
    const p = page();
    p.run();
    const health = await waitFor("health", () => p.last("health"));
    await waitFor("the DM list", () => p.last("dms"));
    assert.strictEqual(health.ok, true, JSON.stringify(health));
    assert.deepStrictEqual(health.missing, []);
    for (const k of ["channels", "privateSort", "users", "readState", "messages", "calls", "older"]) assert.ok(health.found[k].length > 0, k);
    assert.strictEqual(health.found.channels[0], "ChannelStore");
    assert.strictEqual(health.older, true);
    const dms = p.last("dms").dms;
    assert.deepStrictEqual(dms.map((d) => d.id), [F2, GROUP, F1, "100000000000000003", NAMED]);
    const by = Object.fromEntries(dms.map((d) => [d.id, d]));
    assert.strictEqual(by[F2].name, "Test Pal");
    assert.strictEqual(by[F2].unread, 2);
    assert.strictEqual(by[F2].group, false);
    assert.strictEqual(by[F2].members, 2);
    assert.strictEqual(by[F2].pic, "", "no avatar hash: no picture");
    assert.strictEqual(by[F1].pic, "avatars/300000000000000001/ha1.png?size=128");
    assert.strictEqual(by[GROUP].name, "Stand-in Friend, Test Pal", "a group's members joined");
    assert.strictEqual(by[GROUP].group, true);
    assert.strictEqual(by[GROUP].members, 3);
    assert.strictEqual(by[GROUP].pic, "channel-icons/" + GROUP + "/gi1.png?size=128");
    assert.strictEqual(by[NAMED].name, "Made-up Group");
    assert.ok(by[F2].last.at > 1.7e12, "a snowflake's time");
    assert.strictEqual(by[F2].last.text, undefined, "the store holds no message of a channel nobody opened");
    assert.strictEqual(p.last("rings").rings.length, 0);
  });

  await check("changes are pushed, coalesced and not repeated", async () => {
    const p = page();
    p.run();
    await waitFor("health", () => p.last("health"));
    await waitFor("the DM list", () => p.last("dms"));
    const before = p.all("dms").length;
    for (let i = 0; i < 6; i++) p.world.say("100000000000000003", "300000000000000003", "burst " + i);
    await waitFor("the burst pushed", () => p.all("dms").length > before);
    await sleep(FAST.coalesce * 6);
    assert.strictEqual(p.all("dms").length, before + 1, "six changes in one window, one snapshot");
    const dms = p.last("dms").dms;
    assert.strictEqual(dms[0].id, "100000000000000003", "it moved to the top");
    assert.strictEqual(dms[0].unread, 6);
    const n = p.posts.length;
    p.world.stores.ReadStateStore.emitChange();
    p.world.stores.UserStore.emitChange();
    await sleep(120);
    assert.strictEqual(p.posts.length, n, "nothing changed: nothing sent");
  });

  await check("opening a conversation routes the page, and its messages are read in every kind", async () => {
    const p = page();
    p.run();
    await waitFor("health", () => p.last("health"));
    assert.strictEqual(p.win.__xsdDirect.open(F1), true);
    assert.deepStrictEqual(p.routes, ["/channels/@me/" + F1]);
    const c = await waitFor("the opened conversation", () => { const x = p.last("conv"); return x && x.id === F1 && x.loaded && x.msgs.length === 15 && x; });
    assert.strictEqual(c.id, F1);
    assert.strictEqual(c.loaded, true);
    assert.strictEqual(c.more, false);
    assert.strictEqual(c.msgs.length, 15);
    const listed = (await waitFor("the DM list holding the opened message", () => { const x = p.last("dms").dms.find((d) => d.id === F1); return x && x.last.text === "" && x; }));
    assert.strictEqual(listed.last.text, "", "an opened conversation's last message is held");
    assert.strictEqual(listed.last.who, "Test Pal");
    const m = c.msgs;
    assert.strictEqual(m[0].author.name, "Stand-in Friend");
    assert.strictEqual(m[0].author.pic, "avatars/300000000000000001/ha1.png?size=128");
    assert.deepStrictEqual(m[0].names, { "300000000000000099": "Me Myself" });
    assert.ok(m[0].text.includes("<@300000000000000099>"));
    assert.strictEqual(m[1].author.id, "300000000000000099");
    assert.ok(m[0].at < m[1].at && m[0].at > 1.7e12);
    assert.strictEqual(m[3].files.length, 2);
    assert.strictEqual(m[3].files[0].ct, "image/png");
    assert.strictEqual(m[4].files[0].ct, "video/mp4");
    assert.strictEqual(m[5].files[0].voice, true);
    assert.strictEqual(m[6].files[0].name, "notes.pdf");
    assert.deepStrictEqual(m[6].stickers, ["Wave Sticker"]);
    assert.strictEqual(m[7].reply.s, "to");
    assert.strictEqual(m[7].reply.who, "Stand-in Friend");
    assert.ok(m[7].reply.tx.startsWith("a custom"));
    assert.strictEqual(m[7].edited, true);
    assert.strictEqual(m[7].type, 19);
    assert.strictEqual(m[8].reply.s, "deleted");
    assert.deepStrictEqual(m[9].embeds.map((e) => [e.type, e.title, e.site]), [["article", "A Page Title", "Example"], ["link", "", "Site Only"], ["gifv", "", ""]]);
    assert.strictEqual(m[10].poll, "Which game tonight?");
    assert.deepStrictEqual(m[11].reactions, [{ id: "", name: "\u{1F44D}", count: 2, me: true }, { id: "777", name: "party", count: 1, me: false }]);
    assert.strictEqual(m[12].type, 3);
    assert.strictEqual(m[13].type, 6);
    assert.strictEqual(m[14].type, 1);
    assert.deepStrictEqual(m[14].mentioned, ["Made-up Mate"]);
    assert.strictEqual(m[0].poll, null);
    assert.strictEqual(m[0].reply, null);
    assert.strictEqual(m[0].state, "SENT");
  });

  await check("the unread line is fixed from the read state at the moment of opening", async () => {
    const p = page();
    p.run();
    await waitFor("health", () => p.last("health"));
    const first = p.world.pool[F2][0].id;
    p.win.__xsdDirect.open(F2);
    const c = await waitFor("the opened conversation", () => { const x = p.last("conv"); return x && x.id === F2 && x; });
    assert.strictEqual(c.unread_from, first, "the page marked it read on opening; the line is where it was");
    const dms = await waitFor("the list marked read", () => { const x = p.last("dms").dms.find((d) => d.id === F2); return x && x.unread === 0 && x; });
    assert.strictEqual(dms.unread, 0, "and the list follows the page");
    p.win.__xsdDirect.open(F1);
    await waitFor("the next conversation", () => { const x = p.last("conv"); return x && x.id === F1 && x.unread_from === ""; });
    assert.strictEqual(p.last("conv").unread_from, "", "nothing was unread");
  });

  await check("older messages by Discord's own action, found by shape", async () => {
    const p = page();
    p.run();
    await waitFor("health", () => p.last("health"));
    p.win.__xsdDirect.open(NAMED);
    let c = await waitFor("the opened conversation with more to read", () => { const x = p.last("conv"); return x && x.id === NAMED && x.msgs.length === 50 && x.more && x; });
    assert.strictEqual(c.msgs.length, 50);
    assert.strictEqual(c.more, true);
    const oldest = c.msgs[0].id;
    assert.strictEqual(p.win.__xsdDirect.older(), true);
    await waitFor("the older messages", () => { const x = p.last("conv"); return x && x.msgs.length === 60 && !x.more && !x.older; });
    assert.strictEqual(JSON.stringify(p.world.fetchLog), JSON.stringify([{ channelId: NAMED, before: oldest, limit: 50 }]));
    c = p.last("conv");
    assert.strictEqual(c.msgs.length, 60);
    assert.strictEqual(c.more, false, "the start of the conversation");
    assert.strictEqual(c.older, false);
  });

  await check("closing forgets the conversation and routes back", async () => {
    const p = page();
    p.run();
    await waitFor("health", () => p.last("health"));
    p.win.__xsdDirect.open(F1);
    await waitFor("the opened conversation", () => { const x = p.last("conv"); return x && x.id === F1; });
    const n = p.all("conv").length;
    p.win.__xsdDirect.close();
    assert.strictEqual(p.routes[p.routes.length - 1], "/channels/@me");
    p.world.say(F1, "300000000000000001", "after");
    await sleep(FAST.coalesce * 6);
    assert.strictEqual(p.all("conv").length, n, "no conversation is read while none is open");
    assert.strictEqual(p.win.__xsdDirect.older(), false);
  });

  await check("an id that is not digits is refused, and nothing is routed", async () => {
    const p = page();
    p.run();
    await waitFor("health", () => p.last("health"));
    assert.strictEqual(p.win.__xsdDirect.open("1; alert(1)"), false);
    assert.deepStrictEqual(p.routes, []);
  });

  await check("a ring is a call the user is ringing in", async () => {
    const p = page();
    p.run();
    await waitFor("health", () => p.last("health"));
    p.world.ring(F1, true);
    const ringing = await waitFor("the ring", () => { const x = p.last("rings"); return x && x.rings.length === 1 && x; });
    assert.deepStrictEqual(ringing.rings, [{ channel: F1, caller: "Stand-in Friend", pic: "avatars/300000000000000001/ha1.png?size=128" }]);
    p.world.ring(F1, false);
    await waitFor("the ring to end", () => { const x = p.last("rings"); return x && x.rings.length === 0; });
    assert.deepStrictEqual(p.last("rings").rings, []);
    // Ringing someone else only is not the user's.
    p.world.calls[F2] = { channelId: F2, ringing: ["300000000000000001"] };
    p.world.stores.CallStore.emitChange();
    await sleep(FAST.coalesce * 6);
    assert.deepStrictEqual(p.last("rings").rings, []);
  });

  await check("a store that is missing is PageChanged's health, and the script tries again slowly", async () => {
    const p = page({ hide: ["ReadStateStore"] });
    p.run();
    const h = await waitFor("the failed health", () => { const x = p.last("health"); return x && x.ok === false && x.missing.includes("readState") && x; });
    assert.strictEqual(h.ok, false);
    assert.ok(h.missing.includes("readState"), JSON.stringify(h));
    assert.strictEqual(p.all("dms").length, 0, "nothing is read without it");
    p.world.late("ReadStateStore");
    await waitFor("the recovered health", () => { const x = p.last("health"); return x && x.ok === true; });
    assert.strictEqual(p.last("health").ok, true, "it came back: " + JSON.stringify(p.last("health")));
    await waitFor("the DM list", () => p.all("dms").length === 1);
  });

  await check("a method that is missing names our key and Discord's method", async () => {
    const p = page({ noMethod: ["MessageStore.getMessages"] });
    p.run();
    const h = await waitFor("the failed health", () => { const x = p.last("health"); return x && x.ok === false && x.missing.join() === "messages.getMessages" && x; });
    assert.strictEqual(h.ok, false);
    assert.deepStrictEqual(h.missing, ["messages.getMessages"]);
  });

  await check("the older-messages action and the call store are optional", async () => {
    const p = page({ hide: ["CallStore"], noMethod: [] });
    p.world.actions.fetchMessages = undefined;
    p.run();
    const h = await waitFor("the health", () => { const x = p.last("health"); return x && x.ok === true && x; });
    assert.strictEqual(h.ok, true, JSON.stringify(h));
    assert.strictEqual(h.older, false);
    assert.deepStrictEqual(h.found.calls, []);
    p.win.__xsdDirect.open(NAMED);
    await waitFor("the opened conversation", () => { const x = p.last("conv"); return x && x.id === NAMED; });
    assert.strictEqual(p.win.__xsdDirect.older(), false);
    assert.deepStrictEqual(p.last("rings").rings, []);
  });

  await check("a store that throws is health, not a crash", async () => {
    const p = page();
    p.run();
    await waitFor("health", () => p.last("health"));
    p.world.stores.MessageStore.getMessages = () => { throw new Error("changed"); };
    p.win.__xsdDirect.open(F1);
    const h = await waitFor("the failed health", () => { const x = p.last("health"); return x && x.ok === false && x; });
    assert.strictEqual(h.ok, false);
    assert.ok(h.missing.includes("messages.getMessages"));
  });

  await check("injected twice, it reads once", async () => {
    const p = page();
    p.run();
    p.run();
    await waitFor("health", () => p.last("health"));
    await waitFor("the DM list", () => p.last("dms"));
    assert.strictEqual(p.all("dms").length, 1);
    assert.strictEqual(p.all("health").length, 1);
    assert.strictEqual(p.world.stores.ChannelStore._l.size, 2, "the DM reader's and voice's, once each");
  });

  await check("the page signing out resets, and resend sends it all again", async () => {
    const p = page();
    p.run();
    await waitFor("health", () => p.last("health"));
    await waitFor("the DM list", () => p.all("dms").length === 1);
    p.world.signOut();
    await waitFor("the reset", () => p.last("reset"));
    assert.ok(p.last("reset"));
    p.world.signOut(false);
    await waitFor("the list read again", () => p.all("dms").length === 2);
    assert.strictEqual(p.all("dms").length, 2, "read again once the user is back");
    p.win.__xsdDirect.resend();
    await waitFor("the resent list", () => p.all("dms").length === 3 && p.all("health").length === 3);
    assert.strictEqual(p.all("dms").length, 3);
    assert.strictEqual(p.all("health").length, 3, "health is sent again with each fresh start");
  });

  await check("the login route stays quiet when nothing is found", async () => {
    const p = page({ hide: ["ChannelStore"] }, { tries: 2 });
    p.win.location.pathname = "/login";
    p.run();
    // The page probes the module cache on each poll; a good few probes means its bounded searches have run. On /login
    // it must still say nothing at all.
    await waitFor("the page to search", () => p.win.__xsdProbe >= 20);
    assert.strictEqual(p.posts.length, 0);
  });

  await check("a page with no chunk global at all is a miss, not an error", async () => {
    const p = page({}, { cap: 60 });
    delete p.win.webpackChunkdiscord_app;
    p.run();
    // Until its health is said: a slow runner takes longer than the cap's few tries (CI on GitHub's runners).
    const h = await waitFor("health", () => p.last("health"), 3000);
    assert.ok(h, "health was said");
    assert.strictEqual(h.ok, false);
  });

  await check("a send routes the page, focuses the box, and is done only when the store shows it sent", async () => {
    const p = page();
    p.run();
    await waitFor("health", () => p.last("health"));
    const typing = await sendText(p, { channel: F1 }, "hello from a test");
    assert.ok(typing, "the page asked for typing: " + JSON.stringify(p.posts.filter((x) => x.k === "act")));
    assert.strictEqual(typing.draft, false);
    assert.deepStrictEqual(p.routes, ["/channels/@me/" + F1]);
    await waitFor("the send to finish", () => acts(p, 1).some((x) => x.stage === "sent"));
    assert.deepStrictEqual(stages(p, 1), ["typing", "sending", "sent"]);
    const [sending, sent] = acts(p).filter((x) => x.stage === "sending" || x.stage === "sent");
    assert.ok(sending.mid && sent.mid && sending.mid !== sent.mid, "the optimistic id, then the real one");
    assert.deepStrictEqual(p.world.received, [{ kind: "message", channel: F1, text: "hello from a test", reply: null }]);
    const h = await waitFor("the health naming the composer", () => { const x = p.last("health"); return x && x.found.composer.length > 0 && x; });
    assert.deepStrictEqual(h.found.composer, ["textbox"], "the box was seen");
    assert.strictEqual(h.ok, true);
    for (const k of ["reply", "react", "ack", "forget"]) assert.ok(h.found[k].length > 0, k);
    assert.strictEqual(h.found.ack[0], "(by shape)");
  });

  await check("the conversation shows the message as SENDING, then SENT, with the optimistic id and then the real one", async () => {
    const p = page();
    p.run();
    await waitFor("health", () => p.last("health"));
    p.win.__xsdDirect.open(F1);
    await waitFor("the opened conversation", () => { const x = p.last("conv"); return x && x.id === F1; });
    await sendText(p, { channel: F1 }, "watch me go");
    let c = await waitFor("the optimistic message", () => {
      const x = p.last("conv");
      const o = x && x.msgs[x.msgs.length - 1];
      return o && o.text === "watch me go" && o.state === "SENDING" && x;
    });
    const out = c.msgs[c.msgs.length - 1];
    assert.strictEqual(out.text, "watch me go");
    assert.strictEqual(out.state, "SENDING");
    assert.strictEqual(out.own, true);
    assert.strictEqual(out.author.id, ME);
    const optimistic = out.id;
    c = await waitFor("the sent message", () => {
      const x = p.last("conv");
      const d = x && x.msgs[x.msgs.length - 1];
      return d && d.text === "watch me go" && d.state === "SENT" && d.id !== optimistic && x;
    });
    const done = c.msgs[c.msgs.length - 1];
    assert.strictEqual(done.state, "SENT");
    assert.notStrictEqual(done.id, optimistic);
    assert.strictEqual(c.msgs.filter((m) => m.text === "watch me go").length, 1, "never both");
    // The conversation was posted before the act said sent: the host never sees the real message after the word.
    let lastConv = -1;
    p.posts.forEach((x, i) => { if (x.k === "conv") lastConv = i; });
    const sentAt = p.posts.findIndex((x) => x.k === "act" && x.stage === "sent");
    assert.ok(sentAt > 0 && lastConv < sentAt, "the fresh conversation comes before 'sent'");
  });

  await check("the same words said before are not taken for the send", async () => {
    const p = page();
    p.run();
    await waitFor("health", () => p.last("health"));
    await sendText(p, { channel: F1, seq: 1 }, "twice");
    await waitFor("the first send", () => stages(p, 1).pop() === "sent");
    assert.strictEqual(stages(p, 1).pop(), "sent");
    p.posts.length = 0;
    p.world.slowMs = 200;
    await sendText(p, { channel: F1, seq: 2 }, "twice");
    await waitFor("the second send to start", () => stages(p, 2).includes("sending"));
    assert.deepStrictEqual(stages(p, 2), ["typing", "sending"], "the earlier one is not this send's sent");
    await waitFor("the second send", () => stages(p, 2).pop() === "sent");
    assert.strictEqual(stages(p, 2).pop(), "sent");
    assert.strictEqual(p.world.received.length, 2);
  });

  await check("a reply is set by Discord's own action, with its channel and message, and goes as a reply", async () => {
    const p = page();
    p.run();
    await waitFor("health", () => p.last("health"));
    const target = p.world.pool[F1][2].id;
    await sendText(p, { channel: F1, reply: target }, "answering you");
    await waitFor("the reply send", () => stages(p, 1).pop() === "sent");
    assert.strictEqual(stages(p, 1).pop(), "sent");
    assert.deepStrictEqual(p.world.received, [{ kind: "message", channel: F1, text: "answering you", reply: target }]);
    assert.deepStrictEqual(p.world.pending, {}, "the pending reply was used up");
  });

  await check("a plain send clears a reply the Dashboard did not ask for", async () => {
    const p = page();
    p.run();
    await waitFor("health", () => p.last("health"));
    p.world.pending[F1] = p.world.pool[F1][0];
    await sendText(p, { channel: F1 }, "no reply here");
    await waitFor("the send", () => stages(p, 1).pop() === "sent");
    assert.deepStrictEqual(p.world.received, [{ kind: "message", channel: F1, text: "no reply here", reply: null }]);
  });

  await check("without Discord's reply action nothing is sent and the key is optional health", async () => {
    const p = page({ noActions: ["reply"] });
    p.run();
    // Until its health is said: the earlier checks' page scripts keep polling in this one node process, so a slow
    // runner can take longer than a fixed pause before this page's first look runs (CI on GitHub's runners).
    const health = await waitFor("health", () => p.last("health"), 3000);
    assert.ok(health, "health was said");
    assert.strictEqual(health.ok, true);
    assert.deepStrictEqual(health.found.reply, []);
    p.win.__xsdDirect.send({ seq: 3, channel: F1, text: "never", reply: p.world.pool[F1][0].id });
    await waitFor("the failed act", () => acts(p, 3).some((x) => x.stage === "failed"));
    const a = acts(p, 3);
    assert.deepStrictEqual(a.map((x) => [x.stage, x.why]), [["failed", "reply action not found"]]);
    assert.deepStrictEqual(p.world.received, []);
    assert.ok(!p.posts.some((x) => x.k === "act" && x.stage === "typing"));
  });

  await check("a reply to a message that is not loaded sends nothing", async () => {
    const p = page();
    p.run();
    await waitFor("health", () => p.last("health"));
    p.win.__xsdDirect.send({ seq: 4, channel: F1, text: "never", reply: "999" });
    await waitFor("the failed act", () => acts(p, 4).some((x) => x.stage === "failed"));
    assert.deepStrictEqual(acts(p, 4).map((x) => x.why), ["reply target not found"]);
  });

  await check("a failed send is the store's SEND_FAILED, with the reason the page's own dialog gives", async () => {
    const p = page();
    p.run();
    await waitFor("health", () => p.last("health"));
    p.world.sendFails = true;
    p.world.failReason = "You are sending messages too fast. Slow down.";
    await sendText(p, { channel: F1 }, "refused text");
    await waitFor("the failed act", () => acts(p, 1).some((x) => x.stage === "failed"));
    const failed = acts(p, 1).pop();
    assert.strictEqual(failed.stage, "failed");
    assert.strictEqual(failed.why, "send refused");
    assert.strictEqual(failed.reason, "You are sending messages too fast. Slow down.");
    assert.ok(failed.mid);
    assert.deepStrictEqual(p.world.received, []);
  });

  await check("a captcha frame after the send is a captcha, and nothing is sent", async () => {
    const p = page();
    p.run();
    await waitFor("health", () => p.last("health"));
    p.world.setCaptcha(true);
    await sendText(p, { channel: F1 }, "checked text");
    await waitFor("the captcha", () => stages(p, 1).includes("captcha"));
    assert.deepStrictEqual(stages(p, 1), ["typing", "captcha"]);
    assert.deepStrictEqual(p.world.received, []);
  });

  await check("no message box in time is a failure naming the box, and the health says no", async () => {
    const p = page();
    p.run();
    await waitFor("health", () => p.last("health"));
    p.win.__xsdDirect.send({ seq: 5, channel: "100000000000000099", text: "lost" });
    await waitFor("the failed act", () => acts(p, 5).some((x) => x.stage === "failed"));
    assert.deepStrictEqual(acts(p, 5).map((x) => [x.stage, x.why]), [["failed", "composer not found"]]);
    assert.deepStrictEqual(p.last("health").found.composer, []);
  });

  await check("one action at a time, and cancel lets the page go", async () => {
    const p = page();
    p.run();
    await waitFor("health", () => p.last("health"));
    p.world.slowMs = 5000;
    assert.strictEqual(p.win.__xsdDirect.send({ seq: 1, channel: F1, text: "first" }), true);
    assert.strictEqual(p.win.__xsdDirect.send({ seq: 2, channel: F1, text: "second" }), false, "busy");
    assert.strictEqual(p.win.__xsdDirect.ack({ seq: 3, channel: F2 }), false);
    p.win.__xsdDirect.cancel();
    assert.strictEqual(p.win.__xsdDirect.ack({ seq: 3, channel: F2 }), true, "free again");
    await sleep(FAST.coalesce * 6);
    assert.deepStrictEqual(stages(p, 1), [], "the cancelled send says nothing more");
  });

  await check("bad asks are refused in the page: ids that are not digits, empty text", async () => {
    const p = page();
    p.run();
    await waitFor("health", () => p.last("health"));
    p.win.__xsdDirect.send({ seq: 1, channel: "1; alert(1)", text: "x" });
    await waitFor("the first refusal", () => acts(p, 1).length > 0);
    p.win.__xsdDirect.send({ seq: 2, channel: F1, text: "  " });
    await waitFor("the second refusal", () => acts(p, 2).length > 0);
    p.win.__xsdDirect.react({ seq: 3, channel: F1, message: "abc", emoji: "x", on: true });
    await waitFor("the third refusal", () => acts(p, 3).length > 0);
    assert.deepStrictEqual([1, 2, 3].map((n) => acts(p, n).map((x) => x.why)), [["page error"], ["page error"], ["page error"]]);
    assert.deepStrictEqual(p.routes, []);
  });

  for (const form of ["positional", "object", "code"]) {
    await check("a reaction by Discord's own action (" + form + " arguments) is done when the store shows it, and again when it is gone", async () => {
      const p = page({ reactForm: form });
      p.run();
      await waitFor("health", () => p.last("health"));
      p.win.__xsdDirect.open(F1);
      await waitFor("the opened conversation", () => { const x = p.last("conv"); return x && x.id === F1; });
      const target = p.world.pool[F1][0].id;
      p.win.__xsdDirect.react({ seq: 1, channel: F1, message: target, emoji: "\u{1F525}", on: true });
      await waitFor("the reaction", () => stages(p, 1).includes("done"));
      assert.deepStrictEqual(stages(p, 1), ["done"]);
      assert.deepStrictEqual(p.world.received, [{ kind: "react", channel: F1, message: target, emoji: "\u{1F525}", on: true }]);
      assert.strictEqual(p.world.pool[F1][0].reactions[0].me, true);
      // Already so: done without asking Discord again.
      p.win.__xsdDirect.react({ seq: 2, channel: F1, message: target, emoji: "\u{1F525}", on: true });
      await waitFor("the second reaction", () => stages(p, 2).includes("done"));
      assert.deepStrictEqual(stages(p, 2), ["done"]);
      assert.strictEqual(p.world.received.length, 1);
      p.win.__xsdDirect.react({ seq: 3, channel: F1, message: target, emoji: "\u{1F525}", on: false });
      await waitFor("the removal", () => stages(p, 3).includes("done"));
      assert.deepStrictEqual(stages(p, 3), ["done"]);
      assert.deepStrictEqual(p.world.pool[F1][0].reactions, []);
    });
  }

  await check("a reaction is added when only Discord's adding function is found; a removal goes through Discord's HTTP utility", async () => {
    const p = page({ reactForm: "code-add-only" });
    p.run();
    await waitFor("health", () => p.last("health"));
    p.win.__xsdDirect.open(F1);
    await waitFor("the opened conversation", () => { const x = p.last("conv"); return x && x.id === F1; });
    const target = p.world.pool[F1][0].id;
    p.win.__xsdDirect.react({ seq: 1, channel: F1, message: target, emoji: "\u{1F525}", on: true });
    await waitFor("the reaction", () => stages(p, 1).includes("done"));
    assert.deepStrictEqual(stages(p, 1), ["done"]);
    p.win.__xsdDirect.react({ seq: 2, channel: F1, message: target, emoji: "\u{1F525}", on: false });
    await waitFor("the removal", () => stages(p, 2).includes("done"));
    assert.deepStrictEqual(stages(p, 2), ["done"]);
    assert.deepStrictEqual(p.world.received.map((r) => r.on), [true, false]);
    assert.deepStrictEqual(p.world.pool[F1][0].reactions, []);
    assert.match(p.last("health").copies, /http yes/);
    assert.match(p.last("health").copies, /react module 2 \[BB\/3\/\d+\/A y4\/2\/\d+\/A\]/);
  });

  await check("a reaction is removed by Discord's one-object removing function that names our own reaction", async () => {
    const p = page({ reactForm: "code-object-remove" });
    p.run();
    await waitFor("health", () => p.last("health"));
    p.win.__xsdDirect.open(F1);
    await waitFor("the opened conversation", () => { const x = p.last("conv"); return x && x.id === F1; });
    const target = p.world.pool[F1][0].id;
    p.win.__xsdDirect.react({ seq: 1, channel: F1, message: target, emoji: "\u{1F525}", on: true });
    await waitFor("the reaction", () => stages(p, 1).includes("done"));
    assert.deepStrictEqual(stages(p, 1), ["done"]);
    p.win.__xsdDirect.react({ seq: 2, channel: F1, message: target, emoji: "\u{1F525}", on: false });
    await waitFor("the removal", () => stages(p, 2).includes("done"));
    assert.deepStrictEqual(stages(p, 2), ["done"]);
    assert.deepStrictEqual(p.world.pool[F1][0].reactions, []);
    assert.ok(!p.world.received.some((r) => r.kind === "wrong remove"));
  });

  await check("a reaction fails plainly without the action, or on a message not loaded", async () => {
    const p = page({ noActions: ["react"] });
    p.run();
    await waitFor("health", () => p.last("health"));
    assert.strictEqual(p.last("health").ok, true);
    p.win.__xsdDirect.react({ seq: 1, channel: F1, message: p.world.pool[F1][0].id, emoji: "x", on: true });
    await waitFor("the failed act", () => acts(p, 1).some((x) => x.stage === "failed"));
    assert.deepStrictEqual(acts(p, 1).map((x) => x.why), ["react action not found"]);
    const q = page();
    q.run();
    await waitFor("health", () => q.last("health"));
    q.win.__xsdDirect.react({ seq: 1, channel: F1, message: "12345", emoji: "x", on: true });
    await waitFor("the failed act", () => acts(q, 1).some((x) => x.stage === "failed"));
    assert.deepStrictEqual(acts(q, 1).map((x) => x.why), ["message not loaded"]);
  });

  await check("a reaction that never shows is not done", async () => {
    const p = page();
    p.run();
    await waitFor("health", () => p.last("health"));
    // Discord's action answers but the store never shows the reaction.
    p.win.__xsdDirect.open(F1);
    await waitFor("the opened conversation", () => { const x = p.last("conv"); return x && x.id === F1; });
    const target = p.world.pool[F1][0];
    Object.defineProperty(target, "reactions", { get: () => [], set: () => {}, configurable: true });
    p.win.__xsdDirect.react({ seq: 1, channel: F1, message: target.id, emoji: "\u{1F44D}", on: true });
    await waitFor("the failure", () => acts(p, 1).some((x) => x.stage === "failed"));
    assert.deepStrictEqual(acts(p, 1).map((x) => [x.stage, x.why]), [["failed", "not shown"]]);
  });

  await check("marking read asks the host for Escape in the conversation, then Discord's own action, done when the unread count is 0", async () => {
    const p = page({ markReadOnOpen: false });
    p.run();
    await waitFor("health", () => p.last("health"));
    assert.strictEqual(p.last("dms").dms.find((d) => d.id === F2).unread, 2);
    p.win.__xsdDirect.ack({ seq: 1, channel: F2 });
    await waitFor("the mark read", () => stages(p, 1).includes("done"));
    // The made-up Discord has no Escape shortcut: the action after it.
    assert.deepStrictEqual(stages(p, 1), ["press", "done"]);
    assert.deepStrictEqual(p.world.received, [{ kind: "read", channel: F2 }]);
    await waitFor("the list marked read", () => p.last("dms").dms.find((d) => d.id === F2).unread === 0);
    assert.strictEqual(p.last("dms").dms.find((d) => d.id === F2).unread, 0);
    p.win.__xsdDirect.ack({ seq: 2, channel: F2 });
    await waitFor("the second ack", () => stages(p, 2).includes("done"));
    assert.deepStrictEqual(stages(p, 2), ["done"], "nothing unread: done");
    assert.strictEqual(p.world.received.length, 1);
    const q = page({ noActions: ["ack"] });
    q.run();
    await waitFor("health", () => q.last("health"));
    assert.strictEqual(q.last("health").ok, true);
    assert.deepStrictEqual(q.last("health").found.ack, []);
    q.win.__xsdDirect.ack({ seq: 1, channel: F2 });
    await waitFor("the ack without the action", () => stages(q, 1).includes("done"));
    // Without the action: the conversation's page is opened for Escape, and this made-up Discord marks it read on
    // opening, so it is done without the action.
    assert.deepStrictEqual(stages(q, 1), ["press", "done"]);
  });

  await check("a conversation opened with unread messages says whether the page read it, and reads it itself if not", async () => {
    const p = page();
    p.run();
    await waitFor("health", () => p.last("health"));
    p.win.__xsdDirect.open(F2);
    await waitFor("the unread conversation read", () => p.all("opened").length === 1);
    assert.deepStrictEqual(p.all("opened"), [{ k: "opened", read: true, acked: false }]);
    p.win.__xsdDirect.open(F1);
    await waitFor("the read conversation", () => { const x = p.last("conv"); return x && x.id === F1; });
    await sleep(FAST.coalesce * 6);
    assert.strictEqual(p.all("opened").length, 1, "nothing was unread: nothing to say");
    const q = page({ markReadOnOpen: false });
    q.run();
    await waitFor("health", () => q.last("health"));
    q.win.__xsdDirect.open(F2);
    await waitFor("the opened read report", () => q.all("opened").length === 1);
    assert.deepStrictEqual(q.all("opened"), [{ k: "opened", read: false, acked: true }]);
    assert.deepStrictEqual(q.world.received, [{ kind: "read", channel: F2 }]);
    await waitFor("the list marked read", () => q.last("dms").dms.find((d) => d.id === F2).unread === 0);
    assert.strictEqual(q.last("dms").dms.find((d) => d.id === F2).unread, 0);
  });

  await check("a failed message of ours is dropped from Discord's store locally, and only that", async () => {
    const p = page();
    p.run();
    await waitFor("health", () => p.last("health"));
    p.world.sendFails = true;
    await sendText(p, { channel: F1 }, "will fail");
    await waitFor("the failed act", () => acts(p, 1).some((x) => x.stage === "failed"));
    const failed = acts(p, 1).pop();
    assert.strictEqual(failed.stage, "failed");
    assert.strictEqual(p.win.__xsdDirect.forget(F1, p.world.pool[F1][0].id), false, "not ours and failed");
    assert.strictEqual(p.win.__xsdDirect.forget(F1, failed.mid), true);
    assert.deepStrictEqual(p.world.deleted, [{ channelId: F1, id: failed.mid, local: true }]);
    assert.strictEqual(p.win.__xsdDirect.forget(F1, failed.mid), false, "gone");
  });

  await check("every message of ours maps to one of three states", async () => {
    const p = page();
    p.run();
    await waitFor("health", () => p.last("health"));
    p.win.__xsdDirect.open(F1);
    await waitFor("the opened conversation", () => { const x = p.last("conv"); return x && x.id === F1 && x.msgs.length > 1; });
    p.world.pool[F1][1].state = "SOMETHING_NEW";
    p.world.stores.MessageStore.emitChange();
    await waitFor("the mapped state", () => p.last("conv").msgs[1].state === "SENT");
    assert.strictEqual(p.last("conv").msgs[1].state, "SENT");
  });

  // ---- voice (#297)
  const G1 = "400000000000000001", G2 = "400000000000000002", G3 = "400000000000000003";
  const LOUNGE = "500000000000000001", GAMES = "500000000000000002", STAGE = "500000000000000004", VOICE1 = "500000000000000011";
  const QUIET = "500000000000000021", VAULT = "500000000000000022";
  const ANA = "300000000000000001", PAL = "300000000000000002";
  const doneOf = (p, seq) => acts(p, seq).find((x) => x.stage === "done" || x.stage === "failed");
  const waitDone = (p, seq) => waitFor("act " + seq + " to finish", () => doneOf(p, seq));

  await check("voice: the stores are found, out of a call there is no channel and the servers are in the user's order", async () => {
    const p = page();
    p.run();
    const health = await waitFor("health", () => { const x = p.last("health"); return x && x.voice_missing && x; });
    assert.strictEqual(health.ok, true);
    assert.deepStrictEqual(health.voice_missing, []);
    for (const k of ["voice", "media", "guilds", "voiceActions", "speaking", "selected", "rtc", "members", "guildOrder", "permissions", "mediaActions", "callActions", "guildChannels"]) assert.ok(health.found[k].length > 0, k);
    assert.strictEqual(health.found.voice[0], "VoiceStateStore");
    assert.ok(health.found.callActions.includes("ring") && health.found.callActions.includes("stopRinging"));
    const v = await waitFor("the voice message", () => p.last("voice"));
    assert.strictEqual(v.channel, "");
    assert.strictEqual(v.me, "Me Myself");
    assert.deepStrictEqual([v.mute, v.deaf, v.people.length, v.guild], [false, false, 0, null]);
    const g = await waitFor("the server list", () => p.last("guilds"));
    assert.deepStrictEqual(g.servers.map((x) => x.id), [G1, G3, G2], "the user's own order, not by name");
    assert.strictEqual(g.ordered, true);
    assert.deepStrictEqual(g.servers[0], { id: G1, name: "Stand-in Server", icon: "gha" });
    assert.strictEqual(g.servers[2].icon, "", "a server without an icon");
  });

  await check("voice: a server's voice and stage channels are read in position order, only those the user may connect to, with who is in them", async () => {
    const p = page();
    p.run();
    await waitFor("health", () => p.last("health"));
    assert.strictEqual(p.win.__xsdDirect.browse("not digits"), false);
    assert.strictEqual(p.win.__xsdDirect.browse(G1), true);
    const s = await waitFor("the browsed server", () => { const x = p.last("server"); return x && x.id === G1 && x; });
    assert.strictEqual(s.id, G1);
    assert.deepStrictEqual(s.channels.map((c) => [c.name, c.type, c.users.length]), [["Lounge", 2, 1], ["Games", 2, 0], ["Stage", 13, 0]], "text channels left out");
    assert.deepStrictEqual(s.channels[0].users, [{ id: ANA, avatar: "ha1" }]);
    p.win.__xsdDirect.browse(G3);
    await waitFor("the second server", () => { const x = p.last("server"); return x && x.channels.map((c) => c.id).join() === QUIET; });
    assert.deepStrictEqual(p.last("server").channels.map((c) => c.id), [QUIET], "the channel the user may not connect to is left out");
    // When the permission store says no to every channel it is not trusted: all are listed.
    p.world.noConnect = [QUIET, VAULT];
    p.world.stores.PermissionStore.emitChange();
    await waitFor("both channels listed", () => { const x = p.last("server"); return x && x.channels.map((c) => c.id).join() === [QUIET, VAULT].join(); });
    assert.deepStrictEqual(p.last("server").channels.map((c) => c.id), [QUIET, VAULT]);
    // Someone joins a channel of the browsed server: pushed.
    p.win.__xsdDirect.browse(G1);
    await waitFor("the server browsed again", () => { const x = p.last("server"); return x && x.id === G1 && x.channels.length === 3; });
    p.world.voiceJoin(GAMES, PAL);
    await waitFor("the joined user", () => p.last("server").channels[1].users.length === 1);
    assert.strictEqual(p.last("server").channels[1].users.length, 1);
    p.win.__xsdDirect.browse(null);
    const n = p.all("server").length;
    p.world.voiceJoin(GAMES, "300000000000000003");
    await sleep(FAST.voiceWindow * 3);
    assert.strictEqual(p.all("server").length, n, "no longer browsing: nothing pushed");
  });

  await check("voice: joining by id shows the Call with the nickname, who is muted, the user's own mute and deafen, and leaving ends it", async () => {
    const p = page();
    p.run();
    await waitFor("health", () => p.last("health"));
    assert.strictEqual(p.win.__xsdDirect.join({ seq: 1, channel: LOUNGE, ring: false }), true);
    const d = await waitDone(p, 1);
    assert.strictEqual(d.stage, "done", JSON.stringify(d));
    assert.deepStrictEqual(p.world.received.filter((r) => r.kind === "join"), [{ kind: "join", channel: LOUNGE }]);
    const v = await waitFor("the joined call", () => { const x = p.last("voice"); return x && x.channel === LOUNGE && x.in && x.rtc && x.people.length === 2 && x; });
    assert.deepStrictEqual([v.channel, v.title, v.in, v.rtc, v.dm], [LOUNGE, "Lounge", true, true, false]);
    assert.deepStrictEqual(v.guild, { id: G1, name: "Stand-in Server", icon: "gha" });
    assert.deepStrictEqual(v.people.map((x) => [x.name, x.me, x.muted, x.deafened]), [["Lounge Regular", false, false, false], ["Me Myself", true, false, false]], "the nickname, else the display name");
    // Joined already: nothing is asked of Discord again.
    p.win.__xsdDirect.join({ seq: 2, channel: LOUNGE, ring: false });
    assert.strictEqual((await waitDone(p, 2)).stage, "done");
    assert.strictEqual(p.world.received.filter((r) => r.kind === "join").length, 1);
    // Mute and deafen: Discord's own functions, done when the store shows the flip.
    p.win.__xsdDirect.mute({ seq: 3 });
    const m = await waitDone(p, 3);
    assert.deepStrictEqual([m.stage, m.on], ["done", true]);
    p.win.__xsdDirect.deafen({ seq: 4 });
    assert.deepStrictEqual([(await waitDone(p, 4)).stage, doneOf(p, 4).on], ["done", true]);
    const v2 = await waitFor("the mute and deafen shown", () => { const x = p.last("voice"); return x && x.mute && x.deaf && x.people.find((y) => y.me).muted && x; });
    assert.deepStrictEqual([v2.mute, v2.deaf, v2.people.find((x) => x.me).muted], [true, true, true]);
    p.win.__xsdDirect.mute({ seq: 5 });
    assert.strictEqual((await waitDone(p, 5)).on, false);
    assert.deepStrictEqual(p.world.received.map((r) => r.kind).filter((k) => k !== "join"), ["mute", "deafen", "mute"]);
    p.win.__xsdDirect.leave({ seq: 6 });
    assert.strictEqual((await waitDone(p, 6)).stage, "done");
    const v3 = await waitFor("the left call", () => { const x = p.last("voice"); return x && x.channel === "" && x.people.length === 0 && x; });
    assert.deepStrictEqual([v3.channel, v3.people.length, v3.deaf], ["", 0, true], "out of the call, the deafen stays");
    assert.strictEqual(p.world.received.filter((r) => r.kind === "leave").length, 1);
  });

  await check("voice: speaking is coalesced to one push a window and not repeated", async () => {
    const p = page();
    p.run();
    await waitFor("health", () => p.last("health"));
    p.win.__xsdDirect.join({ seq: 1, channel: LOUNGE, ring: false });
    await waitDone(p, 1);
    // The joined state complete (rtc/people too), then a quiet window so the join's own trailing voice push cannot be
    // counted as the speaking push.
    await waitFor("the joined call", () => { const x = p.last("voice"); return x && x.channel === LOUNGE && x.in && x.rtc && x; });
    await sleep(FAST.voiceWindow);
    const before = p.all("voice").length;
    // All 14 changes happen in one synchronous turn, so they fall in one coalescing window whatever the machine does.
    for (let i = 0; i < 14; i++) p.world.voiceSpeak(ANA, i % 2 === 0);
    p.world.voiceSpeak(ANA, true);
    await waitFor("the speaking push", () => p.all("voice").length > before);
    // A quiet window second, to catch any per-change push a broken coalescing would add.
    await sleep(FAST.voiceWindow * 3);
    const pushed = p.all("voice").length - before;
    assert.strictEqual(pushed, 1, "14 changes in one window: " + pushed + " pushes");
    assert.deepStrictEqual(p.last("voice").speaking, [ANA]);
    const n = p.posts.length;
    p.world.stores.SpeakingStore.emitChange();
    await sleep(FAST.voiceWindow * 3);
    assert.strictEqual(p.posts.length, n, "nothing changed: nothing sent");
  });

  await check("voice: a DM's call is joined by its id and rings the other person only when nobody is in it", async () => {
    const p = page();
    p.run();
    await waitFor("health", () => p.last("health"));
    p.win.__xsdDirect.join({ seq: 1, channel: F1, ring: true });
    const d = await waitDone(p, 1);
    assert.deepStrictEqual([d.stage, d.ring], ["done", "yes"]);
    assert.deepStrictEqual(p.world.received.filter((r) => r.kind === "ring"), [{ kind: "ring", channel: F1 }]);
    const v = await waitFor("the DM call", () => { const x = p.last("voice"); return x && x.channel === F1 && x.dm && x; });
    assert.deepStrictEqual([v.dm, v.title], [true, "Stand-in Friend"], "a DM is titled by the other person");
    // Another person already in the call: nobody to ring.
    p.win.__xsdDirect.leave({ seq: 2 });
    await waitDone(p, 2);
    p.world.voiceJoin(F2, PAL);
    p.win.__xsdDirect.join({ seq: 3, channel: F2, ring: true });
    const d2 = await waitDone(p, 3);
    assert.deepStrictEqual([d2.stage, d2.ring], ["done", ""]);
    assert.strictEqual(p.world.received.filter((r) => r.kind === "ring").length, 1);
  });

  await check("voice: a ring is answered by joining, which ends it, and declined by Discord's own stop, done when CallStore no longer rings", async () => {
    const p = page();
    p.run();
    await waitFor("health", () => p.last("health"));
    p.world.ring(F1, true);
    await waitFor("the ring", () => { const x = p.last("rings"); return x && x.rings.length === 1; });
    assert.strictEqual(p.last("rings").rings.length, 1);
    p.win.__xsdDirect.join({ seq: 1, channel: F1, ring: false });
    assert.strictEqual((await waitDone(p, 1)).stage, "done");
    await waitFor("the ring ended", () => p.last("rings").rings.length === 0);
    assert.strictEqual(p.last("rings").rings.length, 0, "answered: the ring ended");
    p.win.__xsdDirect.leave({ seq: 2 });
    await waitDone(p, 2);
    p.world.ring(F2, true);
    await waitFor("the second ring", () => p.last("rings").rings.length === 1);
    p.win.__xsdDirect.decline({ seq: 3, channel: F2 });
    assert.strictEqual((await waitDone(p, 3)).stage, "done");
    assert.deepStrictEqual(p.world.received.filter((r) => r.kind === "stop-ringing"), [{ kind: "stop-ringing", channel: F2 }]);
    await waitFor("the second ring ended", () => p.last("rings").rings.length === 0);
    assert.strictEqual(p.last("rings").rings.length, 0);
    // Not ringing: done at once, nothing asked.
    p.win.__xsdDirect.decline({ seq: 4, channel: F2 });
    assert.strictEqual((await waitDone(p, 4)).stage, "done");
    assert.strictEqual(p.world.received.filter((r) => r.kind === "stop-ringing").length, 1);
  });

  await check("voice: a join that does not connect in time leaves and fails; an action Discord lacks fails plainly", async () => {
    const p = page();
    p.world;
    p.run();
    p.world.connectMs = 5000;
    await waitFor("health", () => p.last("health"));
    p.win.__xsdDirect.join({ seq: 1, channel: LOUNGE, ring: false });
    const d = await waitDone(p, 1);
    assert.strictEqual(d.stage, "failed");
    // The reason names which way was tried (the made-up page has no Join Voice button) and what the stores showed.
    assert.strictEqual(d.why, "not connected (way no button, action; selected yes, voice state no, rtc not connected)");
    assert.strictEqual(p.world.received.filter((r) => r.kind === "leave").length, 1, "left, so nothing is half joined");
    assert.strictEqual(p.world.voiceChannel, null);
    const q = page({ noActions: ["voice", "media", "call"] });
    q.run();
    await waitFor("health", () => q.last("health"));
    assert.strictEqual(q.last("health").ok, true);
    assert.ok(q.last("health").voice_missing.includes("voiceActions"), JSON.stringify(q.last("health").voice_missing));
    assert.strictEqual(q.all("voice").length, 0, "no voice read without what it requires");
    q.win.__xsdDirect.join({ seq: 1, channel: LOUNGE, ring: false });
    assert.deepStrictEqual([(await waitDone(q, 1)).why], ["voice action not found"]);
    q.win.__xsdDirect.mute({ seq: 2 });
    assert.strictEqual((await waitDone(q, 2)).why, "media action not found");
    q.win.__xsdDirect.decline({ seq: 3, channel: F1 });
    assert.strictEqual((await waitDone(q, 3)).why, "call action not found");
  });

  await check("voice: a missing voice store is voice's alone: the Direct Messages are still read and health stays ok", async () => {
    const p = page({ hide: ["VoiceStateStore", "MediaEngineStore"] });
    p.run();
    const h = await waitFor("the health naming voice's misses", () => { const x = p.last("health"); return x && x.voice_missing.length === 2 && x; });
    assert.strictEqual(h.ok, true, JSON.stringify(h));
    assert.deepStrictEqual(h.missing, []);
    assert.deepStrictEqual(h.voice_missing.sort(), ["media", "voice"]);
    assert.strictEqual(p.last("dms").dms.length, 5);
    assert.strictEqual(p.all("voice").length, 0);
    // The store loads later: found again, and voice is read.
    p.world.late("VoiceStateStore");
    p.world.late("MediaEngineStore");
    await waitFor("voice recovered", () => { const x = p.last("health"); return x && x.voice_missing.length === 0 && p.all("voice").length >= 1; });
    assert.deepStrictEqual(p.last("health").voice_missing, []);
    assert.strictEqual(p.all("voice").length >= 1, true);
  });

  await check("voice: a required voice method that throws is named, never a break of the DMs", async () => {
    const p = page();
    p.run();
    await waitFor("health", () => p.last("health"));
    p.world.stores.VoiceStateStore.getVoiceStatesForChannel = () => { throw new Error("changed"); };
    p.world.voiceChannel = LOUNGE;
    p.world.stores.SelectedChannelStore.emitChange();
    const h = await waitFor("the named failure", () => { const x = p.last("health"); return x && x.voice_missing.includes("voice.getVoiceStatesForChannel") && x; });
    assert.strictEqual(h.ok, true);
    assert.deepStrictEqual(h.voice_missing, ["voice.getVoiceStatesForChannel"]);
  });

  process.exit(failed ? 1 : 0);
})();
