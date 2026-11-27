(() => {
  const dates = document.getElementById("custom-dates");
  if (!dates) return;

  const { locale, t } = DashboardI18n;
  const monthFormat = new Intl.DateTimeFormat(locale, { month: "long", timeZone: "UTC" });
  const weekdayFormat = new Intl.DateTimeFormat(locale, { weekday: "short", timeZone: "UTC" });
  const dayFormat = new Intl.DateTimeFormat(locale, { dateStyle: "full", timeZone: "UTC" });
  const calendarLocale = new Intl.Locale(locale);
  const weekInfo = calendarLocale.getWeekInfo?.() ?? calendarLocale.weekInfo;
  const weekStart = (weekInfo?.firstDay ?? (["de", "fr", "it", "zh"].includes(calendarLocale.language) ? 1 : 7)) % 7;
  const pad = (n) => String(n).padStart(2, "0");
  const key = (date) => [
    String(date.getUTCFullYear()).padStart(4, "0"), pad(date.getUTCMonth() + 1), pad(date.getUTCDate()),
  ].join("-");

  // Work with the proxy's wall-clock date, independently of the browser's time zone.
  function makeDate(year, month, day) {
    const date = new Date(0);
    date.setUTCFullYear(year, month, day);
    return date;
  }
  function parse(text) {
    const match = /^(\d{4})-(\d{2})-(\d{2})(?:[T ](\d{2}):(\d{2})(?::(\d{2}))?)?$/.exec(text.trim());
    if (!match) return null;
    const date = makeDate(+match[1], +match[2] - 1, +match[3]);
    if (key(date) !== match[0].slice(0, 10)) return null;
    const time = match[4] ? [match[4], match[5], match[6] ?? "00"] : null;
    if (time && (+time[0] > 23 || +time[1] > 59 || +time[2] > 59)) return null;
    return { date, time };
  }

  const today = parse(dates.dataset.today || "");
  if (!today) return;
  let active = null;

  function close(restoreFocus = false) {
    if (!active) return;
    const { panel, trigger, opener } = active;
    active = null;
    closeSelectMenu(panel);
    panel.remove();
    trigger.setAttribute("aria-expanded", "false");
    trigger.removeAttribute("aria-controls");
    if (restoreFocus) opener.focus({ preventScroll: true });
  }

  function position() {
    if (!active) return;
    const { panel, field } = active;
    const rect = field.getBoundingClientRect();
    const viewport = window.visualViewport;
    const top = Math.max(viewport?.offsetTop ?? 0, document.querySelector(".topbar")?.getBoundingClientRect().bottom ?? 0);
    const bottom = viewport ? viewport.offsetTop + viewport.height : window.innerHeight;
    const below = bottom - rect.bottom - 10;
    const above = rect.top - top - 10;
    const flip = below < panel.scrollHeight + 2 && above > below;
    panel.toggleAttribute("data-above", flip);
    panel.style.setProperty("--picker-space", Math.max(80, Math.floor(flip ? above : below)) + "px");
  }

  function open(field, input, trigger, opener) {
    close();
    const from = input.name === "from";
    const value = parse(input.value);
    const peer = dates.querySelector(from ? "#date-to" : "#date-from");
    let selected = value?.date ?? parse(peer.value)?.date ?? today.date;
    const initialTime = value?.time ?? (from ? ["00", "00", "00"] : ["23", "59", "59"]);

    const panel = document.createElement("div");
    panel.id = input.id + "-picker";
    panel.className = "datetime-popover";
    panel.setAttribute("role", "dialog");
    panel.setAttribute("aria-label", t(from ? "Start date and time" : "End date and time"));
    panel.innerHTML = `
      <div class="picker-monthbar">
        <button type="button" class="picker-prev" aria-label="Previous month">‹</button>
        <select class="picker-month" aria-label="Month"></select>
        <input type="number" class="picker-year" aria-label="Year" min="0" max="9999" step="1" inputmode="numeric">
        <button type="button" class="picker-next" aria-label="Next month">›</button>
      </div>
      <div class="picker-weekdays" aria-hidden="true"></div>
      <div class="picker-days" role="group" aria-label="Calendar days"></div>
      <div class="picker-time"></div>
      <div class="picker-actions">
        <button type="button" class="picker-clear">Clear</button>
        <button type="button" class="picker-today">Today</button>
        <button type="button" class="picker-cancel">Cancel</button>
        <button type="button" class="picker-apply">Set time</button>
      </div>`;

    for (const element of panel.querySelectorAll("[aria-label]")) {
      element.setAttribute("aria-label", t(element.getAttribute("aria-label")));
    }
    for (const button of panel.querySelectorAll(".picker-actions button")) {
      button.textContent = t(button.textContent);
    }
    const month = panel.querySelector(".picker-month");
    const year = panel.querySelector(".picker-year");
    const days = panel.querySelector(".picker-days");
    const prev = panel.querySelector(".picker-prev");
    const next = panel.querySelector(".picker-next");
    for (let i = 0; i < 12; i++) month.add(new Option(monthFormat.format(makeDate(2026, i, 1)), i + 1));
    const week = panel.querySelector(".picker-weekdays");
    // January 4, 2026 was a Sunday. Rotate the headings and the grid together.
    for (let i = 0; i < 7; i++) {
      const cell = document.createElement("span");
      cell.textContent = weekdayFormat.format(makeDate(2026, 0, 4 + weekStart + i));
      week.append(cell);
    }
    const times = ["Hour", "Minute", "Second"].map((name, index) => {
      const label = document.createElement("label");
      label.textContent = t(name);
      const select = document.createElement("select");
      select.id = input.id + "-" + name.toLowerCase();
      label.htmlFor = select.id;
      select.setAttribute("aria-label", t(name));
      const maximum = index === 0 ? 23 : 59;
      for (let i = 0; i <= maximum; i++) select.add(new Option(pad(i), pad(i)));
      select.value = initialTime[index];
      label.append(select);
      panel.querySelector(".picker-time").append(label);
      return select;
    });

    function render(focusDay = false) {
      const y = selected.getUTCFullYear();
      const m = selected.getUTCMonth();
      year.value = String(y).padStart(4, "0");
      month.value = String(m + 1);
      syncSelect(month);
      prev.disabled = y === 0 && m === 0;
      next.disabled = y === 9999 && m === 11;
      const first = (makeDate(y, m, 1).getUTCDay() - weekStart + 7) % 7;
      const fragment = document.createDocumentFragment();
      for (let i = 0; i < 42; i++) {
        const date = makeDate(y, m, 1 - first + i);
        const stamp = key(date);
        const button = document.createElement("button");
        button.type = "button";
        button.className = "picker-day";
        button.dataset.date = stamp;
        button.textContent = date.getUTCDate();
        button.setAttribute("aria-label", dayFormat.format(date));
        const chosen = stamp === key(selected);
        button.setAttribute("aria-pressed", String(chosen));
        button.tabIndex = chosen ? 0 : -1;
        if (stamp === dates.dataset.today) button.setAttribute("aria-current", "date");
        button.toggleAttribute("data-outside", date.getUTCMonth() !== m);
        button.disabled = date.getUTCFullYear() < 0 || date.getUTCFullYear() > 9999;
        fragment.append(button);
      }
      days.replaceChildren(fragment);
      if (focusDay) days.querySelector('[aria-pressed="true"]').focus({ preventScroll: true });
    }

    function changeMonth(y, m, focusDay = false) {
      const end = makeDate(y, m + 1, 0);
      if (end.getUTCFullYear() < 0 || end.getUTCFullYear() > 9999) return;
      selected = makeDate(y, m, Math.min(selected.getUTCDate(), end.getUTCDate()));
      render(focusDay);
    }
    function moveMonth(by, focusDay = false) {
      changeMonth(selected.getUTCFullYear(), selected.getUTCMonth() + by, focusDay);
    }

    month.addEventListener("change", () => changeMonth(selected.getUTCFullYear(), Number(month.value) - 1));
    function changeYear() {
      if (/^\d{1,4}$/.test(year.value)) changeMonth(Number(year.value), selected.getUTCMonth());
      else year.value = String(selected.getUTCFullYear()).padStart(4, "0");
    }
    year.addEventListener("change", changeYear);
    year.addEventListener("keydown", (event) => {
      if (event.key === "Enter") {
        event.preventDefault();
        changeYear();
        days.querySelector('[aria-pressed="true"]').focus();
      }
    });
    prev.addEventListener("click", () => moveMonth(-1));
    next.addEventListener("click", () => moveMonth(1));
    days.addEventListener("click", (event) => {
      const button = event.target.closest(".picker-day");
      if (!button || button.disabled) return;
      selected = parse(button.dataset.date).date;
      render(true);
    });
    days.addEventListener("keydown", (event) => {
      const weekday = (selected.getUTCDay() - weekStart + 7) % 7;
      const offsets = { ArrowLeft: -1, ArrowRight: 1, ArrowUp: -7, ArrowDown: 7,
        Home: -weekday, End: 6 - weekday };
      if (event.key === "PageUp" || event.key === "PageDown") {
        event.preventDefault();
        moveMonth((event.key === "PageUp" ? -1 : 1) * (event.shiftKey ? 12 : 1), true);
      } else if (Object.hasOwn(offsets, event.key)) {
        event.preventDefault();
        const date = makeDate(selected.getUTCFullYear(), selected.getUTCMonth(), selected.getUTCDate() + offsets[event.key]);
        if (date.getUTCFullYear() >= 0 && date.getUTCFullYear() <= 9999) {
          selected = date;
          render(true);
        }
      }
    });
    function commit(text) {
      input.value = text;
      input.dispatchEvent(new Event("input", { bubbles: true }));
      input.dispatchEvent(new Event("change", { bubbles: true }));
      close(true);
    }
    panel.querySelector(".picker-today").addEventListener("click", () => {
      selected = today.date;
      render(true);
    });
    panel.querySelector(".picker-clear").addEventListener("click", () => commit(""));
    panel.querySelector(".picker-cancel").addEventListener("click", () => close(true));
    panel.querySelector(".picker-apply").addEventListener("click", () => {
      commit(key(selected) + " " + times.map((select) => select.value).join(":"));
    });
    active = { field, panel, trigger, opener };
    trigger.setAttribute("aria-expanded", "true");
    trigger.setAttribute("aria-controls", panel.id);
    field.append(panel);
    enhanceSelects(panel);
    render();
    position();
    days.querySelector('[aria-pressed="true"]').focus({ preventScroll: true });
  }

  for (const field of dates.querySelectorAll(".datetime-field")) {
    const input = field.querySelector('input[name="from"], input[name="to"]');
    const trigger = field.querySelector(".datetime-trigger");
    trigger.hidden = false;
    trigger.addEventListener("click", () => {
      if (active?.field === field) close(true);
      else open(field, input, trigger, trigger);
    });
    input.addEventListener("keydown", (event) => {
      if (event.key === "ArrowDown") {
        event.preventDefault();
        open(field, input, trigger, input);
      }
    });
    input.addEventListener("input", () => {
      if (active?.field === field && document.activeElement === input) close();
    });
  }
  // Tabbing out dismisses the draft without pulling focus back into the field.
  for (const event of ["pointerdown", "focusin"]) {
    document.addEventListener(event, ({ target }) => {
      if (active && !active.field.contains(target) && !selectMenuBelongsTo(target, active.field)) close();
    });
  }
  dates.addEventListener("keydown", (event) => {
    if (event.key === "Escape" && active) {
      event.preventDefault();
      close(true);
    }
  });
  document.getElementById("time").addEventListener("change", () => close());
  window.addEventListener("resize", position);
  window.addEventListener("scroll", position, { passive: true });
  window.visualViewport?.addEventListener("resize", position);
})();
