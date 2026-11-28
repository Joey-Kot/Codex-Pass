(() => {
  const dates = document.getElementById("custom-dates");
  const trigger = document.getElementById("range-trigger");
  const select = document.getElementById("time");
  if (!dates || !trigger) return;

  const { locale, t } = DashboardI18n;
  const field = dates.closest(".time-field");
  const clockIcon = dates.querySelector("#picker-clock");
  const inputs = [dates.querySelector("#date-from"), dates.querySelector("#date-to")];
  const compact = mobileDashboard;
  const touch = window.matchMedia("(pointer: coarse)");
  const calendar = { timeZone: "UTC" };
  const monthFormat = new Intl.DateTimeFormat(locale, { ...calendar, month: "long", year: "numeric" });
  const weekdayFormat = new Intl.DateTimeFormat(locale, { ...calendar, weekday: "short" });
  const dayFormat = new Intl.DateTimeFormat(locale, { ...calendar, dateStyle: "full" });
  const dateFormat = new Intl.DateTimeFormat(locale, { ...calendar, month: "short", day: "numeric" });
  const rangeFormat = new Intl.DateTimeFormat(locale, {
    ...calendar, month: "short", day: "numeric", hour: "2-digit", minute: "2-digit", hourCycle: "h23",
  });
  const defaults = ["00:00:00", "23:59:59"];
  const pad = (n) => String(n).padStart(2, "0");
  const key = (date) => [
    String(date.getUTCFullYear()).padStart(4, "0"), pad(date.getUTCMonth() + 1), pad(date.getUTCDate()),
  ].join("-");

  // Use UTC date arithmetic to keep the picker on the proxy's wall clock.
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
  function monthOf(date) {
    return date.getUTCFullYear() * 12 + date.getUTCMonth();
  }
  function inMonth(month, day) {
    return makeDate(Math.floor(month / 12), month % 12, day);
  }
  function button(className, label, glyph = label) {
    const element = document.createElement("button");
    element.type = "button";
    element.className = className;
    element.textContent = glyph;
    if (glyph !== label) element.setAttribute("aria-label", label);
    return element;
  }

  const today = parse(dates.dataset.today)?.date;
  if (!today) return;

  let opened = null;
  function updateLabel() {
    const bounds = inputs.map((input) => {
      const value = parse(input.value);
      if (!value) return null;
      if (!value.time) return dateFormat.format(value.date);
      value.date.setUTCHours(...value.time);
      return rangeFormat.format(value.date);
    });
    const [start, end] = bounds;
    trigger.querySelector("[data-range-value]").textContent = start && end
      ? start + " – " + end
      : start ? t("From") + " " + start : end ? t("To") + " " + end : t("Custom range");
  }

  function close(restoreFocus) {
    if (!opened) return;
    opened.panel.remove();
    opened = null;
    trigger.setAttribute("aria-expanded", "false");
    trigger.removeAttribute("aria-controls");
    if (restoreFocus) trigger.focus({ preventScroll: true });
  }

  function position() {
    if (!opened) return;
    const { panel } = opened;
    const viewport = window.visualViewport;
    const left = viewport?.offsetLeft ?? 0;
    const top = Math.max(viewport?.offsetTop ?? 0, document.querySelector(".topbar").getBoundingClientRect().bottom);
    const width = viewport?.width ?? document.documentElement.clientWidth;
    const bottom = (viewport?.offsetTop ?? 0) + (viewport?.height ?? window.innerHeight);
    const rect = field.querySelector(".select-wrap").getBoundingClientRect();
    if (!compact.matches && (rect.bottom <= top || rect.top >= bottom)) {
      close(false);
      return;
    }
    const margin = compact.matches ? 16 : 8;
    const panelWidth = Math.max(1, Math.min(752, width - 2 * margin));
    panel.style.width = panelWidth + "px";
    panel.style.left = Math.max(left + margin, Math.min(rect.left, left + width - panelWidth - margin)) + "px";
    if (compact.matches) {
      const gap = 8;
      panel.style.maxHeight = Math.max(1, bottom - top - 2 * gap) + "px";
      panel.style.top = Math.max(top + gap, Math.min(rect.bottom + gap, bottom - gap - panel.offsetHeight)) + "px";
      return;
    }
    const below = bottom - rect.bottom - 2 * margin;
    const above = rect.top - top - 2 * margin;
    const flip = panel.scrollHeight > below && above > below;
    panel.style.maxHeight = Math.max(1, flip ? above : below) + "px";
    panel.style.top = (flip ? rect.top - margin - panel.offsetHeight : rect.bottom + margin) + "px";
  }

  function open() {
    if (opened) return;
    closeSelectMenu();
    const values = inputs.map((input) => parse(input.value));
    let active = 0;
    let focusDate = values[0]?.date ?? values[1]?.date ?? today;
    let firstMonth = initialMonth();
    let openTime = null;

    const panel = document.createElement("div");
    panel.className = "datetime-popover";
    panel.id = "range-picker";
    panel.setAttribute("role", "dialog");
    panel.setAttribute("aria-label", t("Custom range"));
    panel.tabIndex = -1;
    const bounds = document.createElement("div");
    bounds.className = "picker-bounds";
    const calendars = document.createElement("div");
    calendars.className = "picker-calendars";
    const months = document.createElement("div");
    months.className = "picker-months";
    const previous = button("picker-prev", t("Previous month"), "‹");
    const next = button("picker-next", t("Next month"), "›");
    calendars.append(previous, months, next);
    const actions = document.createElement("div");
    actions.className = "picker-actions";
    const message = document.createElement("p");
    message.className = "picker-message";
    message.setAttribute("role", "alert");
    const cancel = button("btn", t("Cancel"));
    const done = button("btn primary", t("Done"));
    actions.append(message, cancel, done);
    panel.append(bounds, calendars, actions);
    const controls = ["Start", "End"].map(renderBound);

    function initialMonth() {
      const start = monthOf(focusDate);
      const end = values[1]?.date;
      return compact.matches || (end && monthOf(end) !== start) ? start : Math.max(0, start - 1);
    }

    function renderBound(label, index) {
      const container = document.createElement("div");
      container.className = "picker-bound";
      const caption = document.createElement("label");
      caption.textContent = t(label);
      caption.htmlFor = "picker-bound-" + index;
      const inputGroup = document.createElement("div");
      inputGroup.className = "picker-inputs";
      const date = document.createElement("input");
      date.type = "text";
      date.id = caption.htmlFor;
      date.placeholder = "YYYY-MM-DD";
      date.autocomplete = "off";
      date.spellcheck = false;
      const raw = inputs[index].value.trim().split(/[T ]/);
      date.value = values[index] ? key(values[index].date) : raw[0];
      const icon = trigger.querySelector(".icon").cloneNode(true);

      const timeWrap = document.createElement("div");
      timeWrap.className = "picker-time-wrap";
      const time = document.createElement("input");
      time.type = "text";
      time.className = "picker-time-value";
      time.setAttribute("aria-label", t(index === 0 ? "Start time" : "End time"));
      time.placeholder = defaults[index];
      time.autocomplete = "off";
      time.spellcheck = false;
      time.value = values[index]?.time?.join(":") ?? raw[1] ?? "";
      const toggle = button("picker-time-toggle", t(index === 0 ? "Choose start time" : "Choose end time"), "");
      toggle.setAttribute("aria-expanded", "false");
      timeWrap.append(clockIcon.content.cloneNode(true), time, toggle);
      inputGroup.append(icon, date, timeWrap);
      container.append(caption, inputGroup);
      bounds.append(container);
      const control = { date, time, timeWrap, toggle };
      for (const item of [date, time, toggle]) {
        item.addEventListener("focus", () => { active = index; });
      }
      date.addEventListener("input", () => {
        const value = parse(date.value);
        if (value && !value.time) {
          focusDate = value.date;
          moveTo(focusDate);
        } else render();
      });
      toggle.addEventListener("click", () => {
        active = index;
        const same = openTime?.control === control;
        hideTime();
        if (!same) showTime(control);
      });
      return control;
    }

    function hideTime() {
      if (!openTime) return;
      openTime.control.toggle.setAttribute("aria-expanded", "false");
      openTime.control.toggle.removeAttribute("aria-controls");
      openTime.menu.remove();
      openTime = null;
    }

    function showTime(control) {
      const menu = document.createElement("div");
      menu.id = "picker-time-options";
      menu.className = "picker-time-options";
      const parts = (/^\d{2}:\d{2}(?::\d{2})?$/.test(control.time.value) ? control.time.value : defaults[active]).split(":");
      const selected = [];
      ["Hour", "Minute", "Second"].forEach((label, column) => {
        const group = document.createElement("div");
        const heading = document.createElement("strong");
        heading.textContent = t(["HH", "MM", "SS"][column]);
        const list = document.createElement("div");
        list.className = "picker-time-list";
        list.setAttribute("role", "listbox");
        list.setAttribute("aria-label", t(label));
        let value = Math.min(column === 0 ? 23 : 59, Number(parts[column] ?? "0"));
        const choose = (option, selectValue) => {
          list.children[value].setAttribute("aria-selected", "false");
          list.children[value].tabIndex = -1;
          value = selectValue;
          option.setAttribute("aria-selected", "true");
          option.tabIndex = 0;
          option.focus();
          parts[column] = pad(value);
          control.time.value = [0, 1, 2].map((i) => {
            const part = Number(parts[i] ?? "0");
            return pad(Math.min(i === 0 ? 23 : 59, part));
          }).join(":");
        };
        for (let i = 0; i < (column === 0 ? 24 : 60); i++) {
          const option = button("picker-time-option", pad(i));
          option.setAttribute("role", "option");
          option.setAttribute("aria-selected", String(value === i));
          option.tabIndex = value === i ? 0 : -1;
          option.addEventListener("click", () => choose(option, i));
          if (value === i) selected.push(option);
          list.append(option);
        }
        list.addEventListener("keydown", (event) => {
          const target = {
            ArrowUp: value - 1, ArrowDown: value + 1, Home: 0, End: list.children.length - 1,
          }[event.key];
          if (target === undefined) return;
          event.preventDefault();
          const i = Math.max(0, Math.min(list.children.length - 1, target));
          choose(list.children[i], i);
        });
        group.append(heading, list);
        menu.append(group);
      });
      control.timeWrap.append(menu);
      openTime = { control, menu };
      control.toggle.setAttribute("aria-controls", menu.id);
      control.toggle.setAttribute("aria-expanded", "true");
      for (const option of selected) option.parentElement.scrollTop = option.offsetTop - option.parentElement.offsetTop;
      selected[0]?.focus({ preventScroll: true });
    }

    function render(focus = false) {
      const count = compact.matches ? 1 : 2;
      const start = parse(controls[0].date.value)?.date;
      const end = parse(controls[1].date.value)?.date;
      const startStamp = start && key(start);
      const endStamp = end && key(end);
      const cursor = key(focusDate);
      previous.disabled = firstMonth === 0;
      next.disabled = firstMonth + count >= 120_000;
      months.replaceChildren();
      let focused;
      for (let i = 0; i < count; i++) {
        const month = firstMonth + i;
        const first = inMonth(month, 1);
        const group = document.createElement("section");
        const header = document.createElement("h3");
        header.textContent = monthFormat.format(first);
        const week = document.createElement("div");
        week.className = "picker-weekdays";
        week.setAttribute("aria-hidden", "true");
        const days = document.createElement("div");
        days.className = "picker-days";
        days.setAttribute("role", "group");
        days.setAttribute("aria-label", header.textContent);
        for (let day = 0; day < 7; day++) {
          const label = document.createElement("span");
          label.textContent = weekdayFormat.format(makeDate(2024, 0, 1 + day));
          week.append(label);
        }
        const offset = (first.getUTCDay() + 6) % 7;
        for (let day = 0; day < 42; day++) {
          const date = inMonth(month, 1 - offset + day);
          const stamp = key(date);
          const option = button("picker-day", dayFormat.format(date), String(date.getUTCDate()));
          const outside = monthOf(date) !== month;
          const isStart = !outside && stamp === startStamp;
          const isEnd = !outside && stamp === endStamp;
          const current = stamp === cursor && !outside;
          option.tabIndex = current ? 0 : -1;
          option.setAttribute("aria-pressed", String(isStart || isEnd));
          option.toggleAttribute("data-outside", outside);
          option.toggleAttribute("data-range", Boolean(!outside && start && end && date >= start && date <= end));
          option.toggleAttribute("data-start", isStart);
          option.toggleAttribute("data-end", isEnd);
          if (!outside && stamp === dates.dataset.today) option.setAttribute("aria-current", "date");
          option.disabled = date.getUTCFullYear() < 0 || date.getUTCFullYear() > 9999;
          option.addEventListener("click", () => chooseDay(date));
          option.addEventListener("keydown", (event) => moveDay(event, date));
          if (current) focused = option;
          days.append(option);
        }
        group.append(header, week, days);
        months.append(group);
      }
      if (focus) focused?.focus({ preventScroll: true });
    }

    function moveTo(date, focus = false) {
      const month = monthOf(date);
      const count = compact.matches ? 1 : 2;
      if (month < 0 || month >= 120_000) return;
      focusDate = date;
      if (month < firstMonth) firstMonth = month;
      if (month >= firstMonth + count) firstMonth = month - count + 1;
      firstMonth = Math.min(firstMonth, 120_000 - count);
      render(focus);
    }
    function chooseDay(date) {
      hideTime();
      const current = controls[active];
      current.date.value = key(date);
      const peer = controls[1 - active];
      const other = parse(peer.date.value)?.date;
      if (other && (active === 0 ? date > other : date < other)) {
        if (active === 0) peer.date.value = "";
        else {
          current.date.value = peer.date.value;
          peer.date.value = key(date);
        }
      }
      active = 1 - active;
      moveTo(date, true);
    }
    function moveDay(event, date) {
      const weekday = (date.getUTCDay() + 6) % 7;
      const offsets = { ArrowLeft: -1, ArrowRight: 1, ArrowUp: -7, ArrowDown: 7, Home: -weekday, End: 6 - weekday };
      let nextDate;
      if (Object.hasOwn(offsets, event.key)) {
        nextDate = inMonth(monthOf(date), date.getUTCDate() + offsets[event.key]);
      } else if (event.key === "PageUp" || event.key === "PageDown") {
        const month = monthOf(date) + (event.key === "PageUp" ? -1 : 1) * (event.shiftKey ? 12 : 1);
        nextDate = inMonth(month, Math.min(date.getUTCDate(), inMonth(month + 1, 0).getUTCDate()));
      } else return;
      event.preventDefault();
      moveTo(nextDate, true);
    }
    function stepMonth(offset) {
      firstMonth += offset;
      const month = Math.max(firstMonth, Math.min(firstMonth + (compact.matches ? 0 : 1), monthOf(focusDate)));
      focusDate = inMonth(month, Math.min(focusDate.getUTCDate(), inMonth(month + 1, 0).getUTCDate()));
      render();
    }

    previous.addEventListener("click", () => stepMonth(-1));
    next.addEventListener("click", () => stepMonth(1));
    cancel.addEventListener("click", () => close(true));
    done.addEventListener("click", () => {
      const text = controls.map(({ date, time }) => {
        const value = date.value.trim();
        return value && time.value.trim() ? value + " " + time.value.trim() : value;
      });
      for (const [i, value] of text.entries()) {
        const parsed = value && parse(value);
        if (value && !parsed) {
          message.textContent = t("Use a valid local date and time in YYYY-MM-DD HH:MM:SS format");
          controls[i].date.focus();
          return;
        }
        if (parsed?.time) text[i] = key(parsed.date) + " " + parsed.time.join(":");
      }
      if (!text[0] && !text[1]) {
        message.textContent = t("Choose a start or end time");
        controls[0].date.focus();
        return;
      }
      const compare = text.map((value, index) => value.length === 10 ? value + " " + defaults[index] : value);
      if (compare[0] && compare[1] && compare[0] > compare[1]) {
        message.textContent = t("End time must be on or after start time");
        (text[0].slice(0, 10) === text[1].slice(0, 10) ? controls[1].time : controls[1].date).focus();
        return;
      }
      for (const [i, value] of text.entries()) inputs[i].value = value;
      updateLabel();
      close(true);
    });
    panel.addEventListener("keydown", (event) => {
      if (event.key === "Enter" && event.target.matches("input")) {
        event.preventDefault();
        done.click();
        return;
      }
      if (event.key !== "Escape") return;
      event.preventDefault();
      if (openTime) {
        const { toggle } = openTime.control;
        hideTime();
        toggle.focus();
      } else close(true);
    });
    panel.addEventListener("pointerdown", (event) => {
      if (openTime && !openTime.control.timeWrap.contains(event.target)) hideTime();
    });
    panel.addEventListener("focusout", (event) => {
      if (event.relatedTarget && event.relatedTarget !== trigger && !panel.contains(event.relatedTarget)) close(false);
    });
    opened = { panel, resize: () => moveTo(focusDate) };
    field.append(panel);
    trigger.setAttribute("aria-controls", panel.id);
    trigger.setAttribute("aria-expanded", "true");
    render();
    position();
    if (opened) (touch.matches ? panel : controls[0].date).focus({ preventScroll: true });
  }

  trigger.addEventListener("click", () => opened ? close(true) : open());
  select.addEventListener("change", () => {
    close(false);
    updateLabel();
    if (select.value === "custom") open();
  });
  document.addEventListener("pointerdown", (event) => {
    if (opened && !opened.panel.contains(event.target) && !trigger.contains(event.target)) close(false);
  });
  document.addEventListener("scroll", (event) => {
    if (opened && !opened.panel.contains(event.target)) position();
  }, true);
  compact.addEventListener("change", () => opened?.resize());
  window.addEventListener("resize", position);
  window.visualViewport?.addEventListener("resize", position);
  window.visualViewport?.addEventListener("scroll", position);
  window.addEventListener("pageshow", updateLabel);
  field.classList.add("has-date-picker");
  updateLabel();
})();
