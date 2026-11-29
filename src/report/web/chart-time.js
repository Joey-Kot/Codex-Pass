function chartAxisDate(locale, axis) {
  const clock = { hour: "2-digit", minute: "2-digit", hourCycle: "h23" };
  const day = { month: "short", day: "numeric" };
  const axisFields = {
    seconds: { ...clock, second: "2-digit" }, time: clock, dateTime: { ...day, ...clock },
    date: day, fullDate: { ...day, year: "numeric" }, month: { year: "numeric", month: "short" }, year: { year: "numeric" },
  };
  return new Intl.DateTimeFormat(locale, { ...axisFields[axis], timeZone: "UTC" });
}

// Keep the proxy's wall clock and its offset, including across DST transitions.
function formatProxyTime(timestamp, formatter, showOffset = false) {
  const parts = /^(.*T[\d:]+)([+-]\d{2}:\d{2})$/.exec(timestamp);
  if (!parts) return timestamp;
  const wallClock = new Date(parts[1] + "Z");
  if (!Number.isFinite(wallClock.getTime())) return timestamp;
  return formatter.format(wallClock) + (showOffset ? " " + parts[2] : "");
}

function chartRangeLabel(start, end, locale, axis) {
  const clock = { hour: "2-digit", minute: "2-digit", hourCycle: "h23", timeZone: "UTC" };
  if (axis === "seconds") clock.second = "2-digit";
  const dateFields = { ...clock, month: "short", day: "numeric" };
  if (["fullDate", "month", "year"].includes(axis) || start.slice(0, 4) !== end.slice(0, 4)) {
    dateFields.year = "numeric";
  }
  const date = new Intl.DateTimeFormat(locale, dateFields);
  const sameDay = start.slice(0, 10) === end.slice(0, 10);
  const offsetChanged = start.slice(-6) !== end.slice(-6);
  const finish = sameDay ? new Intl.DateTimeFormat(locale, clock) : date;
  return [formatProxyTime(start, date, offsetChanged), formatProxyTime(end, finish, offsetChanged)].join(" – ");
}

function drawRingLabels(context, { x, y, inner }, count, caption, style) {
  const gap = Math.min(4, inner * .1);
  const lines = [
    { text: count, size: Math.min(34, inner * .60), weight: 690, color: "--ink" },
    { text: caption, size: Math.min(12, inner * .35), weight: 400, color: "--chart-axis-text" },
  ];
  context.textAlign = "center";
  context.textBaseline = "middle";
  const measured = lines.map(({ text, size, weight, color }) => {
    const font = `${weight} ${size}px ${style.fontFamily}`;
    context.font = font;
    const metrics = context.measureText(text);
    const { actualBoundingBoxLeft: left, actualBoundingBoxRight: right,
      actualBoundingBoxAscent: ascent, actualBoundingBoxDescent: descent } = metrics;
    return {
      text, font, color,
      width: left + right || metrics.width,
      height: ascent + descent || size,
      offsetX: (left - right) / 2 || 0,
      offsetY: (ascent - descent) / 2 || 0,
    };
  });
  for (const [i, { scale, offsetY }] of layoutRingLabels(inner, measured, gap).entries()) {
    const line = measured[i];
    context.save();
    context.translate(x, y + offsetY);
    context.scale(scale, scale);
    context.font = line.font;
    context.fillStyle = style.getPropertyValue(line.color).trim();
    context.fillText(line.text, line.offsetX, line.offsetY);
    context.restore();
  }
}

function compactChartAxis(locale, axis, starts) {
  const formats = (axis === "dateTime" ? ["date", "time"] : [axis]).map(kind => chartAxisDate(locale, kind));
  return starts.map(start => formats.map(format => formatProxyTime(start, format)));
}

function drawCompactChartAxis(context, labels, xOf, { width, left, right, bottom }) {
  const widths = labels.map(rows => Math.max(...rows.map(row => Math.min(width, context.measureText(row).width))));
  const gap = 7;
  const maxLabels = labels[0].length > 1 ? 4 : 8;
  const count = Math.min(labels.length, maxLabels, Math.max(1, Math.floor((right - left) / (Math.max(...widths) + gap)) + 1));
  const center = i => Math.max(widths[i] / 2, Math.min(xOf(i), width - widths[i] / 2));
  const last = labels.length - 1;
  const lastStart = center(last) - widths[last] / 2;
  let previousEnd = -Infinity;
  context.textBaseline = "top";
  context.textAlign = "center";
  for (let tick = 0; tick < count; tick++) {
    const i = count === 1 ? 0 : Math.round(tick * last / (count - 1));
    const x = center(i);
    const half = widths[i] / 2;
    if (x - half < previousEnd + gap) continue;
    if (i > 0 && i < last && x + half + gap > lastStart) continue;
    for (const [row, label] of labels[i].entries()) context.fillText(label, x, bottom + 6 + 12 * row, width);
    previousEnd = x + half;
  }
}

function bindChartPointer(canvas, inspect, clear, scrub = false) {
  const card = canvas.closest(".chart-card");
  const slop = 7;
  let touch = null;
  let outside = null;
  const origin = (event) => ({ id: event.pointerId, x: event.clientX, y: event.clientY });
  const isTap = (event, start) => Math.hypot(event.clientX - start.x, event.clientY - start.y) < slop;
  canvas.addEventListener("pointerdown", (event) => {
    if (event.pointerType === "mouse") inspect(event);
    else if (event.isPrimary) touch = { ...origin(event), dragging: false };
  });
  canvas.addEventListener("pointermove", (event) => {
    if (event.pointerType === "mouse") {
      inspect(event);
      return;
    }
    if (touch?.id !== event.pointerId) return;
    if (!touch.dragging) {
      const dx = Math.abs(event.clientX - touch.x);
      const dy = Math.abs(event.clientY - touch.y);
      if (Math.max(dx, dy) < slop) return;
      if (!scrub || dy > dx) {
        touch = null;
        return;
      }
      touch.dragging = true;
      canvas.setPointerCapture(event.pointerId);
    }
    inspect(event, true);
  });
  canvas.addEventListener("pointerup", (event) => {
    if (touch?.id !== event.pointerId) return;
    if (touch.dragging || isTap(event, touch)) inspect(event, touch.dragging);
    touch = null;
  });
  const cancel = ({ pointerId }) => {
    if (touch?.id === pointerId) touch = null;
    if (outside?.id === pointerId) outside = null;
  };
  canvas.addEventListener("lostpointercapture", cancel);
  const hoverArea = scrub ? card : canvas;
  hoverArea.addEventListener("pointerleave", (event) => {
    if (event.pointerType === "mouse") clear();
  });
  // A touch immediately after scrubbing may deliver pointer events without a click.
  document.addEventListener("pointerdown", (event) => {
    if (event.isPrimary && event.pointerType !== "mouse") outside = card.contains(event.target) ? null : origin(event);
  });
  document.addEventListener("pointerup", (event) => {
    if (outside?.id !== event.pointerId) return;
    if (isTap(event, outside)) clear();
    outside = null;
  });
  document.addEventListener("pointercancel", cancel);
  document.addEventListener("click", ({ target }) => {
    if (!card.contains(target)) clear();
  });
  // Keep touch selections until another gesture or an outside tap, while clearing on keyboard blur.
  card.addEventListener("focusout", ({ target, relatedTarget }) => {
    if (target.matches(":focus-visible") && !card.contains(relatedTarget)) clear();
  });
}

function chartLabel(text) {
  const label = document.createElement("span");
  for (const [index, part] of text.split("/").entries()) {
    if (index) label.append("/", document.createElement("wbr"));
    label.append(part);
  }
  return label;
}

function chartLineToggle(legend, label, color, checked = true) {
  const toggle = document.createElement("label");
  toggle.className = "line-toggle";
  toggle.style.setProperty("--series", "var(" + color + ")");
  const box = document.createElement("input");
  box.type = "checkbox";
  box.checked = checked;
  toggle.append(box, chartLabel(label));
  legend.append(toggle);
  return box;
}

function chartStat(label, value, color, showSwatch = true) {
  const stat = document.createElement("span");
  stat.className = "chart-stat";
  if (color) stat.style.setProperty("--series", "var(" + color + ")");
  if (showSwatch && color) stat.append(chartSwatch(color));
  const name = chartLabel(label);
  const count = document.createElement("strong");
  count.textContent = value;
  stat.append(name, count);
  return stat;
}

function chartSwatch(color) {
  const swatch = document.createElement("span");
  swatch.className = "chart-swatch";
  swatch.style.setProperty("--series", "var(" + color + ")");
  swatch.setAttribute("aria-hidden", "true");
  return swatch;
}

function chartTooltip(card, { scrollable = false } = {}) {
  const panel = document.createElement("div");
  panel.className = "chart-tooltip";
  panel.hidden = true;
  panel.setAttribute("aria-hidden", "true");
  if (scrollable) panel.setAttribute("role", "region");
  const output = document.createElement("output");
  output.className = "chart-sr-only";
  output.setAttribute("aria-live", "polite");
  card.append(panel, output);
  return {
    panel,
    show(title, rows, color, announce = false) {
      const heading = document.createElement("strong");
      if (color) heading.append(chartSwatch(color));
      heading.append(title);
      panel.replaceChildren(heading);
      for (const [label, value, swatch] of rows) {
        const row = document.createElement("div");
        row.className = "chart-tooltip-row";
        const stat = chartStat(label, value, swatch);
        row.append(stat);
        panel.append(row);
      }
      panel.hidden = false;
      if (scrollable) {
        panel.scrollTop = 0;
        panel.setAttribute("aria-label", title);
      }
      if (announce) output.textContent = [title, ...rows.map(([label, value]) => label + " " + value)].join(" · ");
    },
    move(canvas, x, y) {
      if (panel.hidden) return;
      const cardBox = card.getBoundingClientRect();
      const rect = canvas.getBoundingClientRect();
      const px = rect.left - cardBox.left + x;
      const py = rect.top - cardBox.top + y;
      const pad = 8;
      const gap = 13;
      // Keep an interactive list over the plot, leaving the series controls reachable.
      const top = scrollable ? Math.max(pad, rect.top - cardBox.top) : pad;
      const bottom = scrollable ? Math.min(card.clientHeight - pad, rect.bottom - cardBox.top) : card.clientHeight - pad;
      if (scrollable) {
        panel.style.setProperty("--chart-tooltip-height", Math.max(0, bottom - top) + "px");
        const overflowing = panel.scrollHeight > panel.clientHeight;
        if (overflowing !== panel.hasAttribute("data-scrollable")) {
          panel.toggleAttribute("data-scrollable", overflowing);
          panel.tabIndex = overflowing ? 0 : -1;
          panel.setAttribute("aria-hidden", String(!overflowing));
        }
      }
      const width = panel.offsetWidth;
      const right = card.clientWidth - width - pad;
      const preferRight = px + gap <= right || px - gap - width < pad;
      panel.style.left = Math.max(pad, Math.min(right, preferRight ? px + gap : px - gap - width)) + "px";
      panel.style.top = Math.max(top, Math.min(bottom - panel.offsetHeight, py - 15)) + "px";
    },
    hide() {
      panel.hidden = true;
      output.textContent = "";
    },
  };
}
