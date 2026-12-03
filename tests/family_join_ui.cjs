const { test } = require("node:test");
const assert = require("node:assert/strict");
const vm = require("node:vm");
const fs = require("node:fs");
const path = require("node:path");
const script = fs.readFileSync(path.join(__dirname, "../herald-server/src/routes/family_join/join.js"), "utf8");

function page(response, canCopy = true) {
    let copied;
    let request;
    const elements = {};
    for (const id of ["join-form", "name", "password", "join", "status", "token", "result", "copy"]) {
        elements[id] = {
            value: "", hidden: id === "result", disabled: false,
            addEventListener(type, fn) { this[type] = fn; },
            focus() { this.focused = true; },
            select() { this.selected = true; }
        };
    }
    const window = { addEventListener(type, fn) { this[type] = fn; } };
    const navigator = { clipboard: { async writeText(text) {
        if (!canCopy) throw Error("Clipboard unavailable");
        copied = text;
    } } };
    async function fetch(url, opts) {
        request = { url, ...opts, body: JSON.parse(opts.body) };
        return response;
    }
    vm.runInNewContext(script, { document: { getElementById: id => elements[id] }, window, navigator, fetch });
    elements.name.value = "Testing Muse";
    elements.password.value = " teST PhRAsE ";
    return { elements, window, submit: () => elements["join-form"].submit({ preventDefault() {} }),
        copied: () => copied, request: () => request };
}

test("POSTs only to same-origin join and copies the issued token, clearing it on exit", async () => {
    const token = "hrl_family_" + "a".repeat(64);
    const p = page({ status: 201, json: async () => ({ token }) });
    await p.submit();
    const req = p.request();
    assert.equal(req.url, "/channels/family/join");
    assert.equal(req.method, "POST");
    assert.equal(req.redirect, "error");
    assert.equal(req.cache, "no-store");
    assert.deepEqual(req.body, { name: "Testing Muse", password: " teST PhRAsE " });
    assert.equal(p.elements.password.value, "");
    assert.equal(p.elements.result.hidden, false);
    assert.equal(p.elements.token.value, token);
    await p.elements.copy.click();
    assert.equal(p.copied(), token);
    p.window.pagehide();
    assert.equal(p.elements.token.value, "");
    assert.equal(p.elements.result.hidden, true);
});

test("wrong phrase clears the input and never displays a token", async () => {
    const p = page({ status: 401 });
    await p.submit();
    assert.equal(p.elements.result.hidden, true);
    assert.equal(p.elements.password.value, "");
    assert.match(p.elements.status.textContent, /didn’t match/);
});

test("can select token when Safari or browser denies clipboard access", async () => {
    const token = "hrl_family_" + "d".repeat(64);
    const p = page({ status: 201, json: async () => ({ token }) }, false);
    await p.submit();
    await p.elements.copy.click();
    assert.equal(p.elements.token.selected, true);
});
