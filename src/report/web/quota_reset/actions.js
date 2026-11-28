(() => {
  const dialog = document.getElementById("quota-confirm");
  let data = document.getElementById("quota-reset-data");
  if (!data || !dialog || typeof dialog.showModal !== "function") return;

  const { t } = DashboardI18n;
  const feedback = document.getElementById("quota-feedback");
  const status = document.getElementById("quota-confirm-status");
  const cancel = document.getElementById("quota-confirm-cancel");
  const close = document.getElementById("quota-confirm-close");
  const confirm = document.getElementById("quota-confirm-redeem");
  const actions = "button.qr-redeem[data-ticket]";
  const messages = new Map([
    ["reset", "Reset credit redeemed."],
    ["already_redeemed", "This credit has already been redeemed."],
    ["nothing_to_reset", "There is no eligible quota window to reset."],
    ["unavailable", "This reset credit is no longer available."],
    ["invalid_ticket", "This confirmation expired. Choose the credit again."],
    ["lookup_failed", "Could not check the current reset credits."],
    ["invalid_request", "The redemption request was rejected."],
    ["forbidden", "The redemption request was rejected."],
  ]);
  const uncertain = "Could not verify the redemption result. Check the current quota and credits before trying again.";
  let selected;
  let busy = false;

  function enableActions() {
    for (const button of data.querySelectorAll(actions)) button.hidden = false;
  }

  async function refreshData() {
    const response = await fetch("/quota-reset", { mode: "same-origin", redirect: "error", cache: "no-store" });
    if (!response.ok) throw new Error("Quota lookup failed");
    const page = new DOMParser().parseFromString(await response.text(), "text/html");
    const next = page.getElementById("quota-reset-data");
    if (!next) throw new Error("Missing quota information");
    DashboardI18n.translate(next);
    data.replaceWith(next);
    data = next;
    enableActions();
  }

  document.addEventListener("click", event => {
    const button = event.target.closest(actions);
    if (!button || !data.contains(button) || button.disabled || busy || dialog.open) return;
    selected = button;
    document.getElementById("quota-confirm-account").textContent = t("Account {n}", { n: button.dataset.account });
    document.getElementById("quota-confirm-credit").textContent = button.dataset.title || t("Reset credit");
    document.getElementById("quota-confirm-expires").textContent = button.dataset.expires;
    const remaining = document.getElementById("quota-confirm-remaining");
    const windows = [...button.closest(".qr-account").querySelectorAll(".qr-window[data-codex]")];
    remaining.replaceChildren();
    for (const quota of windows.length ? windows : [null]) {
      const row = document.createElement("div");
      const label = document.createElement("dt");
      const value = document.createElement("dd");
      const period = quota?.querySelector(".qr-period").textContent;
      label.textContent = t("Current remaining quota") + (windows.length > 1 ? " · " + period : "");
      value.textContent = quota?.querySelector(".qr-balance strong").textContent ?? "—";
      row.append(label, value);
      remaining.append(row);
    }
    status.textContent = "";
    dialog.showModal();
    cancel.focus();
  });
  cancel.addEventListener("click", () => dialog.close());
  close.addEventListener("click", () => dialog.close());
  dialog.addEventListener("cancel", event => { if (busy) event.preventDefault(); });
  dialog.addEventListener("close", () => { selected = null; });

  confirm.addEventListener("click", async () => {
    if (!selected || !dialog.open || busy) return;
    busy = true;
    const token = selected.dataset.ticket;
    selected.disabled = true;
    confirm.disabled = true;
    cancel.disabled = true;
    close.disabled = true;
    status.textContent = t("Redeeming reset credit…");
    let message = uncertain;
    try {
      const response = await fetch("/quota-reset/redeem", {
        method: "POST",
        mode: "same-origin",
        referrerPolicy: "same-origin",
        redirect: "error",
        headers: { "Content-Type": "application/json", "X-Quota-Action": "1" },
        body: JSON.stringify({ token }),
      });
      const result = await response.json();
      message = messages.get(result.code) ?? uncertain;
    } catch {
      // A lost response can follow a successful redemption. Only repeat the read.
    }
    dialog.close();
    feedback.textContent = t(message);
    feedback.tabIndex = -1;
    feedback.focus({ preventScroll: true });
    data.setAttribute("aria-busy", "true");
    try {
      await refreshData();
    } catch {
      feedback.append(" " + t("Could not refresh the quota and credits. Reload this page."));
    } finally {
      data.removeAttribute("aria-busy");
      cancel.disabled = false;
      confirm.disabled = false;
      close.disabled = false;
      busy = false;
    }
  });
  enableActions();
})();
