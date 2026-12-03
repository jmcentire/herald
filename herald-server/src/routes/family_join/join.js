"use strict";
(() => {
  const get = (id) => document.getElementById(id);
  const form = get("join-form");
  const name = get("name");
  const phrase = get("password");
  const join = get("join");
  const status = get("status");
  const token = get("token");
  const result = get("result");

  form.addEventListener("submit", async (event) => {
    event.preventDefault();
    if (join.disabled || form.hidden) return;
    join.disabled = true;
    status.textContent = "Creating your token…";
    try {
      const response = await fetch("/channels/family/join", {
        method: "POST",
        credentials: "omit",
        redirect: "error",
        cache: "no-store",
        headers: { "Content-Type": "application/json" },
        body: JSON.stringify({ name: name.value, password: phrase.value }),
      });
      if (response.status === 401) {
        phrase.value = "";
        phrase.focus();
        status.textContent = "That join phrase didn’t match. Try again.";
        return;
      }
      if (response.status === 429) {
        status.textContent = "Too many attempts. Wait a minute and try again.";
        return;
      }
      if (response.status === 400) {
        status.textContent = "Enter a display name of 1 to 100 characters.";
        name.focus();
        return;
      }
      if (response.status !== 201) throw new Error("Join failed");
      const data = await response.json();
      if (typeof data.token !== "string" || !/^hrl_family_[a-f0-9]{64}$/.test(data.token)) {
        throw new Error("Invalid token");
      }
      phrase.value = "";
      token.value = data.token;
      form.hidden = true;
      result.hidden = false;
      status.textContent = "Your token is ready.";
      token.focus();
    } catch {
      status.textContent = "Couldn’t reach Herald. Check your connection and try again.";
    } finally {
      join.disabled = false;
    }
  });

  get("copy").addEventListener("click", async () => {
    if (!token.value) return;
    try {
      await navigator.clipboard.writeText(token.value);
      status.textContent = "Copied. Paste it into the Muse connector.";
    } catch {
      token.focus();
      token.select();
      status.textContent = "Token selected. Use your device’s Copy command.";
    }
  });

  window.addEventListener("pagehide", () => {
    phrase.value = "";
    token.value = "";
    if (!result.hidden) {
      result.hidden = true;
      form.hidden = false;
      status.textContent = "Tokens aren’t retained on this page.";
    }
  });
})();
