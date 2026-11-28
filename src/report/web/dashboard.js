const mobileDashboard = window.matchMedia("(max-width: 740px)");
const timeRange = document.getElementById("time");
const dates = document.getElementById("custom-dates");
if (timeRange && dates) {
  function updateDates() {
    const custom = timeRange.value === "custom";
    dates.hidden = !custom;
    for (const input of dates.querySelectorAll("input")) {
      input.disabled = !custom;
    }
    document.getElementById("range-trigger").hidden = !custom;
    timeRange.closest(".time-field").classList.toggle("is-custom", custom);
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
const navigation = document.querySelector(".site-nav");
const currentPage = navigation.querySelector('[aria-current="page"]');
const navToggle = document.getElementById("mobile-nav-toggle");
const topbar = navToggle.closest(".topbar");
const navBackdrop = topbar.querySelector(".mobile-nav-backdrop");

function setNavigation(open, restoreFocus = false) {
  if (open) closeSelectMenu();
  topbar.classList.toggle("nav-open", open);
  navBackdrop.hidden = !open;
  navToggle.setAttribute("aria-expanded", String(open));
  navToggle.setAttribute("aria-label", DashboardI18n.t(open ? "Close navigation" : "Open navigation"));
  if (restoreFocus) navToggle.focus({ preventScroll: true });
}

navToggle.addEventListener("click", (event) => {
  const open = navBackdrop.hidden;
  setNavigation(open);
  if (open && event.detail === 0) (currentPage ?? navigation.firstElementChild)?.focus();
});
function dismissNavigation({ target }) {
  if (!navBackdrop.hidden && !navToggle.contains(target) && !navigation.contains(target)) setNavigation(false);
}
document.addEventListener("pointerdown", dismissNavigation);
document.addEventListener("focusin", dismissNavigation);
document.addEventListener("keydown", (event) => {
  if (event.key === "Escape" && !navBackdrop.hidden) {
    event.preventDefault();
    setNavigation(false, true);
  }
});
navigation.addEventListener("click", (event) => {
  if (!navBackdrop.hidden && event.target.closest("a")) setNavigation(false);
});
mobileDashboard.addEventListener("change", () => setNavigation(false));
if (currentPage && !mobileDashboard.matches) {
  const overshoot = currentPage.getBoundingClientRect().right - navigation.getBoundingClientRect().right;
  if (overshoot > 0) navigation.scrollLeft += overshoot;
}

function layoutRingLabels(innerRadius, sizes, gap = 0) {
  const paddedDiameter = 2 * (innerRadius - Math.min(8, innerRadius * .16));
  // The corners of this rectangle fit inside the padded circle.
  const width = paddedDiameter * .85;
  const height = paddedDiameter * .51;
  const fitted = sizes.map((line) => {
    const scale = Math.min(1, width / Math.max(1, line.width));
    return { scale, height: line.height * scale };
  });
  const stackedHeight = fitted.reduce((sum, line) => sum + line.height, gap * (fitted.length - 1));
  const heightScale = Math.min(1, height / Math.max(1, stackedHeight));
  let top = -stackedHeight * heightScale / 2;
  return fitted.map((line) => {
    const lineHeight = line.height * heightScale;
    const placement = { scale: line.scale * heightScale, offsetY: top + lineHeight / 2 };
    top += lineHeight + gap * heightScale;
    return placement;
  });
}

const activityTotal = document.querySelector(".activity-total");
if (activityTotal) {
  const svg = activityTotal.parentElement.querySelector("svg");
  const track = svg.querySelector(".ring-track");
  const lines = Array.from(activityTotal.children);
  function fitActivityTotal() {
    const diameter = parseFloat(getComputedStyle(svg).width);
    if (!(diameter > 0)) return;
    const stroke = parseFloat(getComputedStyle(track).strokeWidth);
    const inner = (track.r.baseVal.value - stroke / 2) * diameter / svg.viewBox.baseVal.width;
    activityTotal.classList.add("labels-fitted");
    const sizes = lines.map((line) => {
      // Resolved layout dimensions exclude the visual transform and browser zoom.
      const { width, height } = getComputedStyle(line);
      return { width: parseFloat(width), height: parseFloat(height) };
    });
    for (const [i, { scale, offsetY }] of layoutRingLabels(inner, sizes).entries()) {
      lines[i].style.setProperty("--ring-label-scale", scale);
      lines[i].style.setProperty("--ring-label-offset", offsetY + "px");
    }
  }
  fitActivityTotal();
  if (typeof ResizeObserver !== "undefined") {
    const observer = new ResizeObserver(fitActivityTotal);
    observer.observe(svg);
    for (const line of lines) observer.observe(line);
  }
  window.addEventListener("resize", fitActivityTotal);
  document.fonts?.addEventListener("loadingdone", fitActivityTotal);
}

const logs = document.querySelector(".log-table");
if (logs) {
  let activeOutcome = null;
  function showOutcome(anchor) {
    activeOutcome?.removeAttribute("data-open");
    activeOutcome = anchor;
    activeOutcome?.setAttribute("data-open", "");
  }
  logs.addEventListener("click", (event) => {
    const trigger = event.target.closest("button.outcome");
    if (!trigger) return;
    const anchor = trigger.closest(".outcome-anchor");
    showOutcome(activeOutcome === anchor ? null : anchor);
  });
  document.addEventListener("pointerdown", ({ target }) => {
    if (activeOutcome && !activeOutcome.contains(target)) showOutcome(null);
  });
  document.addEventListener("keydown", (event) => {
    if (event.key === "Escape") showOutcome(null);
  });
}

const quotaWindows = document.getElementById("quota-windows");
if (quotaWindows) {
  const link = quotaWindows.querySelector("a");
  const message = link.parentElement;
  async function loadQuota() {
    if (quotaWindows.getAttribute("aria-busy") === "true") return;
    quotaWindows.setAttribute("aria-busy", "true");
    message.textContent = DashboardI18n.t("Loading quota…");
    if (!message.isConnected) quotaWindows.replaceChildren(quotaWindows.firstElementChild, message);
    try {
      const response = await fetch(link.href, { mode: "same-origin", redirect: "error" });
      if (!response.ok) throw new Error("Quota request failed");
      // The fallback link also opens this same-origin fragment without JavaScript.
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
