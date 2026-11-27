const timeRange = document.getElementById("time");
const dates = document.getElementById("custom-dates");
if (timeRange && dates) {
  function updateDates() {
    const custom = timeRange.value === "custom";
    dates.hidden = !custom;
    for (const input of dates.querySelectorAll("input")) {
      input.disabled = !custom;
    }
  }
  timeRange.addEventListener("change", updateDates);
  window.addEventListener("pageshow", updateDates);
  updateDates();
}

for (const select of document.querySelectorAll("select[data-autosubmit]")) {
  select.addEventListener("change", () => select.form.requestSubmit());
}
const languageSelect = document.getElementById("dashboard-language");
const themeToggle = document.getElementById("theme-toggle");
const prefs = DashboardPreferences;
const root = document.documentElement;

function applyTheme(theme) {
  const changed = root.dataset.theme !== theme;
  root.dataset.theme = theme;
  const label = DashboardI18n.t(theme === "dark" ? "Switch to light mode" : "Switch to dark mode");
  themeToggle.title = label;
  themeToggle.setAttribute("aria-label", label);
  if (changed) document.dispatchEvent(new Event("dashboardthemechange"));
}
function restorePreferences() {
  if (prefs.language() !== DashboardI18n.locale) {
    location.reload();
    return;
  }
  languageSelect.value = DashboardI18n.locale;
  applyTheme(prefs.theme());
}
languageSelect.addEventListener("change", () => {
  prefs.save(prefs.languageKey, languageSelect.value);
  // Navigation keeps the current route, applied filters, sort and pagination.
  location.reload();
});
themeToggle.addEventListener("click", () => {
  const theme = root.dataset.theme === "dark" ? "light" : "dark";
  prefs.save(prefs.themeKey, theme);
  applyTheme(theme);
});
window.addEventListener("storage", event => {
  if (event.key === prefs.languageKey || event.key === prefs.themeKey || event.key === null) restorePreferences();
});
window.addEventListener("pageshow", event => {
  if (event.persisted) restorePreferences();
});
restorePreferences();
document.querySelector(".header-preferences").hidden = false;
document.documentElement.classList.add("js");
enhanceSelects(document);

const quotaWindows = document.getElementById("quota-windows");
if (quotaWindows) {
  const link = quotaWindows.querySelector("a");
  const message = link.parentElement;
  async function loadQuota() {
    if (quotaWindows.getAttribute("aria-busy") === "true") return;
    quotaWindows.setAttribute("aria-busy", "true");
    message.textContent = DashboardI18n.t("Loading quota…");
    quotaWindows.replaceChildren(message);
    try {
      const response = await fetch(link.href, { mode: "same-origin", redirect: "error" });
      if (!response.ok) throw new Error("Quota request failed");
      // This same-origin endpoint renders the same quota table for the no-script link.
      quotaWindows.innerHTML = await response.text();
      DashboardI18n.translate(quotaWindows);
    } catch {
      link.textContent = DashboardI18n.t("Retry");
      message.replaceChildren(DashboardI18n.t("Quota unavailable.") + " ", link);
    } finally {
      quotaWindows.removeAttribute("aria-busy");
    }
  }
  link.addEventListener("click", event => {
    event.preventDefault();
    loadQuota();
  });
  window.addEventListener("pageshow", event => {
    if (event.persisted) loadQuota();
  });
  loadQuota();
}
