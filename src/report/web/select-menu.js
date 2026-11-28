const { enhanceSelects, syncSelect, closeSelectMenu, selectMenuBelongsTo } = (() => {
  const controls = new WeakMap();
  let sequence = 0;
  let open = null;

  function syncSelect(select) {
    const trigger = controls.get(select);
    if (!trigger) return;
    const value = trigger.querySelector(".select-value");
    if (select.multiple) {
      // The empty first option represents an unrestricted filter and is exclusive.
      const all = select.options[0];
      if (all?.value === "") all.selected = !Array.from(select.selectedOptions).some(option => option !== all);
      const labels = Array.from(select.selectedOptions, option => option.label);
      trigger.title = labels.join(", ");
      trigger.querySelector(".select-summary").textContent = trigger.title;
      const count = trigger.querySelector(".select-extra");
      count.hidden = labels.length < 2;
      count.textContent = count.hidden ? "" : "+" + (labels.length - 1);
    }
    const selected = select.selectedOptions[0];
    value.textContent = selected?.label ?? "";
    if (selected?.lang) value.lang = selected.lang;
    else value.removeAttribute("lang");
    trigger.disabled = select.matches(":disabled");
    if (open?.select === select) {
      if (select.multiple && !trigger.disabled) {
        open.items.forEach((item, index) => item.setAttribute("aria-selected", String(select.options[index].selected)));
      } else closeSelectMenu();
    }
  }

  function closeSelectMenu(container) {
    if (!open || (container && !container.contains(open.select))) return;
    open.menu.remove();
    open.trigger.setAttribute("aria-expanded", "false");
    open.trigger.removeAttribute("aria-controls");
    open.trigger.removeAttribute("aria-activedescendant");
    open = null;
  }

  // The listbox lives outside the calendar so neither it nor a table footer clips the options.
  function selectMenuBelongsTo(target, container) {
    return Boolean(open && container.contains(open.select) && open.menu.contains(target));
  }

  function position() {
    if (!open) return;
    const { select, trigger, menu } = open;
    const rect = trigger.getBoundingClientRect();
    const viewport = window.visualViewport;
    const left = viewport?.offsetLeft ?? 0;
    const top = viewport?.offsetTop ?? 0;
    const width = viewport?.width ?? document.documentElement.clientWidth;
    const height = viewport?.height ?? window.innerHeight;
    if (!rect.height || rect.bottom <= top || rect.top >= top + height) {
      closeSelectMenu();
      return;
    }
    const wideFilter = mobileDashboard.matches && !!select.closest(".filters");
    const margin = wideFilter ? 16 : 6;
    const availableWidth = Math.max(1, width - 2 * margin);
    menu.style.minWidth = Math.min(rect.width, availableWidth) + "px";
    menu.style.width = wideFilter ? availableWidth + "px" : "max-content";
    menu.style.maxWidth = Math.min(availableWidth, Math.max(360, rect.width)) + "px";
    menu.style.maxHeight = "";
    const desired = menu.offsetHeight;
    const below = top + height - rect.bottom - 2 * margin;
    const above = rect.top - top - 2 * margin;
    const flip = desired > below && above > below;
    menu.style.maxHeight = Math.max(1, Math.min(desired, flip ? above : below)) + "px";
    const x = Math.max(left + margin, Math.min(rect.left, left + width - margin - menu.offsetWidth));
    menu.style.left = x + "px";
    menu.style.top = (flip ? rect.top - margin - menu.offsetHeight : rect.bottom + margin) + "px";
  }

  function highlight(index, scroll = true) {
    if (!open) return;
    const { trigger, menu, items } = open;
    const item = items[index];
    if (!item || item.hidden || item.hasAttribute("aria-disabled")) return;
    items[open.active]?.removeAttribute("data-active");
    open.active = index;
    item.setAttribute("data-active", "");
    trigger.setAttribute("aria-activedescendant", item.id);
    if (scroll) {
      const top = item.offsetTop - menu.clientTop;
      if (top < menu.scrollTop) menu.scrollTop = top;
      else if (top + item.offsetHeight > menu.scrollTop + menu.clientHeight) {
        menu.scrollTop = top + item.offsetHeight - menu.clientHeight;
      }
    }
  }

  function commit() {
    if (!open) return;
    const { trigger, select, active } = open;
    if (select.multiple) {
      if (active < 0 || select.matches(":disabled")) return;
      const option = select.options[active];
      if (active === 0 && option.value === "") {
        if (option.selected) return;
        select.selectedIndex = active;
      } else option.selected = !option.selected;
    } else {
      closeSelectMenu();
      trigger.focus({ preventScroll: true });
      if (active < 0 || active === select.selectedIndex || select.matches(":disabled")) return;
      select.selectedIndex = active;
    }
    syncSelect(select);
    select.dispatchEvent(new Event("input", { bubbles: true }));
    select.dispatchEvent(new Event("change", { bubbles: true }));
  }

  function show(select, trigger) {
    closeSelectMenu();
    if (select.matches(":disabled")) return;
    const menu = document.createElement("div");
    menu.className = "select-menu";
    if (select.id === "time") menu.classList.add("time-menu");
    menu.id = trigger.id + "-listbox";
    menu.setAttribute("role", "listbox");
    if (select.multiple) menu.setAttribute("aria-multiselectable", "true");
    menu.setAttribute("aria-label", trigger.getAttribute("aria-label"));
    const items = [];
    const enabled = [];
    for (const option of select.options) {
      const item = document.createElement("div");
      item.className = "select-option";
      item.id = menu.id + "-" + option.index;
      item.dataset.index = String(option.index);
      item.setAttribute("role", "option");
      item.setAttribute("aria-selected", String(option.selected));
      item.textContent = option.label;
      if (select.id === "time" && option.value === "custom") {
        item.dataset.custom = "";
        const icon = select.parentElement.querySelector(".icon").cloneNode(true);
        icon.classList.add("select-custom-icon", "mobile-only");
        item.append(icon);
      }
      if (option.lang) item.lang = option.lang;
      item.hidden = Boolean(option.closest("[hidden]:not(select)"));
      if (option.matches(":disabled")) item.setAttribute("aria-disabled", "true");
      else if (!item.hidden) enabled.push(option.index);
      menu.append(item);
      items.push(item);
    }
    open = { select, trigger, menu, items, enabled, active: -1, prefix: "", lastKey: 0 };
    trigger.setAttribute("aria-controls", menu.id);
    trigger.setAttribute("aria-expanded", "true");
    document.body.append(menu);
    position();
    highlight(enabled.includes(select.selectedIndex) ? select.selectedIndex : enabled[0]);
    menu.addEventListener("mousedown", (event) => {
      // Cancel mouse focus transfer (including a tap's synthetic mouse event), not touch scrolling.
      if (event.button === 0) event.preventDefault();
    });
    menu.addEventListener("pointermove", (event) => {
      const item = event.target.closest(".select-option");
      if (event.pointerType === "mouse" && item) highlight(Number(item.dataset.index), false);
    });
    menu.addEventListener("click", (event) => {
      const item = event.target.closest(".select-option");
      if (!item || item.hasAttribute("aria-disabled")) return;
      highlight(Number(item.dataset.index), false);
      commit();
    });
  }

  function typeahead(letter) {
    const { select, enabled, active } = open;
    const now = performance.now();
    const prefix = (now - open.lastKey < 700 ? open.prefix : "") + letter.toLowerCase();
    open.lastKey = now;
    open.prefix = prefix;
    const start = enabled.indexOf(active);
    const find = (query, offset) => {
      for (let i = 0; i < enabled.length; i++) {
        const index = enabled[(Math.max(0, start + offset) + i) % enabled.length];
        if (select.options[index].label.toLowerCase().startsWith(query)) return index;
      }
    };
    let index = find(prefix, prefix.length === 1 ? 1 : 0);
    // Repeating a letter cycles matches, while "00" can still select midnight.
    if (index === undefined && [...prefix].every((c) => c === prefix[0])) {
      open.prefix = prefix[0];
      index = find(open.prefix, 1);
    }
    highlight(index);
  }

  function keydown(event, select, trigger) {
    if (event.isComposing || event.ctrlKey || event.metaKey) return;
    const expanded = open?.trigger === trigger;
    if (event.key === "Tab") {
      if (expanded) {
        if (select.multiple) closeSelectMenu();
        else commit();
      }
      return;
    }
    if (event.key === "Escape") {
      if (!expanded) return;
      event.preventDefault();
      event.stopPropagation();
      closeSelectMenu();
      return;
    }
    const printable = event.key.length === 1 && event.key !== " " && !event.altKey;
    if (!printable && !["ArrowDown", "ArrowUp", "Home", "End", "Enter", " "].includes(event.key)) return;
    event.preventDefault();
    if (!expanded) show(select, trigger);
    if (!open) return;
    const { enabled, active } = open;
    if (printable) typeahead(event.key);
    else if (event.key === "Home") highlight(enabled[0]);
    else if (event.key === "End") highlight(enabled.at(-1));
    else if (!expanded) return;
    else if (event.key === "Enter" || event.key === " ") commit();
    else {
      const offset = event.key === "ArrowDown" ? 1 : -1;
      highlight(enabled[Math.max(0, Math.min(enabled.length - 1, enabled.indexOf(active) + offset))]);
    }
  }

  function enhanceSelects(container) {
    for (const select of container.querySelectorAll("select")) {
      if ((!select.multiple && select.size > 1) || controls.has(select)) continue;
      const trigger = document.createElement("button");
      trigger.type = "button";
      trigger.id = select.id ? select.id + "-trigger" : "select-trigger-" + ++sequence;
      trigger.className = "select-trigger";
      trigger.setAttribute("role", "combobox");
      trigger.setAttribute("aria-haspopup", "listbox");
      trigger.setAttribute("aria-expanded", "false");
      const labels = Array.from(select.labels);
      const name = select.getAttribute("aria-label") || labels.map((label) => label.textContent.trim()).join(" ");
      trigger.setAttribute("aria-label", name);
      const description = select.getAttribute("aria-describedby");
      if (description) trigger.setAttribute("aria-describedby", description);
      for (const label of labels) label.htmlFor = trigger.id;
      const value = document.createElement("span");
      value.className = "select-value";
      const arrow = document.createElement("span");
      arrow.className = "select-arrow";
      arrow.setAttribute("aria-hidden", "true");
      trigger.append(value, arrow);
      if (select.multiple) {
        const count = document.createElement("span");
        count.className = "select-extra";
        count.setAttribute("aria-hidden", "true");
        const summary = document.createElement("span");
        summary.id = trigger.id + "-selection";
        summary.className = "select-summary";
        summary.hidden = true;
        trigger.append(count, summary);
        trigger.setAttribute("aria-describedby", [summary.id, description].filter(Boolean).join(" "));
      }
      select.after(trigger);
      controls.set(select, trigger);
      syncSelect(select);
      select.hidden = true;
      select.addEventListener("change", () => syncSelect(select));
      trigger.addEventListener("click", () => {
        trigger.focus({ preventScroll: true });
        if (open?.trigger === trigger) closeSelectMenu();
        else show(select, trigger);
      });
      trigger.addEventListener("keydown", (event) => keydown(event, select, trigger));
    }
  }

  function dismissOutside({ target }) {
    if (open && !open.trigger.contains(target) && !open.menu.contains(target)) closeSelectMenu();
  }
  document.addEventListener("pointerdown", dismissOutside);
  document.addEventListener("focusin", dismissOutside);
  document.addEventListener("scroll", (event) => {
    if (open && !open.menu.contains(event.target)) position();
  }, true);
  window.addEventListener("resize", position);
  window.visualViewport?.addEventListener("resize", position);
  window.visualViewport?.addEventListener("scroll", position);
  document.addEventListener("reset", (event) => {
    queueMicrotask(() => event.target.querySelectorAll("select").forEach(syncSelect));
  });
  window.addEventListener("pageshow", () => document.querySelectorAll("select").forEach(syncSelect));
  return { enhanceSelects, syncSelect, closeSelectMenu, selectMenuBelongsTo };
})();
