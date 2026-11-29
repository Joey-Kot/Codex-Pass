const chartPaletteSize = 8;

function chartSeriesColor(index) {
  return "--chart-pie-" + (index + 1);
}

function mountSharePie(card, entries, {
  metric, units, otherLabel, otherDetailsLabel, emptyMessage, summaryDetail,
  compactCounts = true,
}) {
  const canvas = card.querySelector("canvas");
  const legend = card.querySelector(".pie-legend");
  const readout = card.querySelector(".chart-readout");
  const empty = card.querySelector(".chart-empty");
  const context = canvas.getContext("2d");
  const { locale, t } = DashboardI18n;
  const integer = new Intl.NumberFormat(locale);
  const displayCount = compactCounts ? compactChartCount(locale) : integer.format;
  const percent = new Intl.NumberFormat(locale, {
    style: "percent", minimumFractionDigits: 2, maximumFractionDigits: 2,
  });
  const metricLabel = t(metric);
  const fullCircle = 2 * Math.PI;
  const startAngle = -Math.PI / 2;
  const colors = new Map();
  const total = entries.reduce((sum, entry) => sum + entry.count, 0n);
  if (total === 0n) {
    canvas.hidden = legend.hidden = true;
    if (readout) readout.hidden = true;
    empty.textContent = t(emptyMessage);
    empty.hidden = false;
    return colors;
  }

  // Entries arrive ranked by count. Keep the full breakdown for the final slice.
  const remaining = entries.length > chartPaletteSize ? entries.slice(chartPaletteSize - 1) : [];
  const slices = entries.slice(0, entries.length - remaining.length).map(({ name, label, count, color, ink }, index) => {
    const sliceColor = color ?? chartSeriesColor(index);
    colors.set(name, sliceColor);
    return { label, count, color: sliceColor, ink };
  });
  if (remaining.length) {
    slices.push({
      label: t(otherLabel),
      count: remaining.reduce((sum, entry) => sum + entry.count, 0n),
      color: "--chart-pie-other",
    });
  }
  let cumulative = 0n;
  for (const slice of slices) {
    cumulative += slice.count;
    slice.end = Number(cumulative) / Number(total) * fullCircle;
  }

  function share(count) {
    const hundredths = (count * 10000n + total / 2n) / total;
    if (count > 0n && hundredths === 0n) return "<" + percent.format(0.0001);
    if (count < total && hundredths === 10000n) return ">" + percent.format(0.9999);
    return percent.format(Number(hundredths) / 10000);
  }

  function formatCount(count, format = integer.format) {
    return t(count === 1n ? units[0] : units[1], { n: format(count) });
  }

  function description(slice) {
    return `${slice.label} · ${formatCount(slice.count)} · ${share(slice.count)}`;
  }

  const summary = (format) => [formatCount(total, format), summaryDetail].filter(Boolean).join(" · ");
  const exactSummary = summary();
  if (readout) {
    readout.textContent = summary(displayCount);
    readout.title = exactSummary;
    readout.setAttribute("aria-label", exactSummary);
  }
  canvas.setAttribute("aria-label", `${card.querySelector("h2").textContent} · ${exactSummary}`);
  const buttons = [];
  const tooltip = chartTooltip(card);
  let active = null;
  let geometry = null;
  let pointer = null;
  let frame = 0;

  function select(index, announce = false) {
    if (index === active && !announce) {
      positionTooltip();
      return;
    }
    if (active !== null) buttons[active].removeAttribute("aria-current");
    active = index;
    if (index === null) tooltip.hide();
    else {
      const slice = slices[index];
      buttons[index].setAttribute("aria-current", "true");
      tooltip.show(slice.label, [[metricLabel, integer.format(slice.count)], [t("Share"), share(slice.count)]], slice.color, announce);
      positionTooltip();
    }
    scheduleDraw();
  }

  function positionTooltip() {
    if (active === null || !geometry) return;
    tooltip.move(canvas, pointer?.x ?? geometry.x + geometry.radius * .6, pointer?.y ?? geometry.y - geometry.radius * .55);
  }

  for (const [i, slice] of slices.entries()) {
    const button = document.createElement("button");
    button.type = "button";
    button.className = "pie-entry";
    button.setAttribute("aria-label", description(slice));
    button.style.setProperty("--series", "var(" + slice.color + ")");
    if (slice.ink) button.style.setProperty("--legend-value", "var(" + slice.ink + ")");
    const swatch = chartSwatch(slice.color);
    swatch.classList.add("pie-swatch");
    const name = chartLabel(slice.label);
    name.className = "pie-model";
    const count = document.createElement("strong");
    count.className = "pie-count";
    count.textContent = displayCount(slice.count);
    count.title = integer.format(slice.count);
    const value = document.createElement("span");
    value.className = "pie-value";
    value.textContent = share(slice.count);
    button.append(swatch, name, count, value);
    button.addEventListener("pointerenter", (event) => {
      if (event.pointerType !== "mouse") return;
      pointer = null;
      select(i);
    });
    button.addEventListener("pointerleave", (event) => {
      if (event.pointerType === "mouse") select(null);
    });
    button.addEventListener("focus", () => {
      if (button.matches(":focus-visible")) {
        pointer = null;
        select(i, true);
      }
    });
    button.addEventListener("click", () => {
      pointer = null;
      select(i, true);
    });
    buttons.push(button);
    legend.append(button);
  }
  if (remaining.length) {
    const details = document.createElement("details");
    details.className = "pie-other";
    const toggle = document.createElement("summary");
    toggle.textContent = t(otherDetailsLabel, { n: integer.format(remaining.length) });
    details.append(toggle);
    // Defer the long tail's DOM until a reader opens its breakdown.
    details.addEventListener("toggle", function showEntries() {
      if (!details.open) return;
      const rows = document.createDocumentFragment();
      for (const { label, count } of remaining) {
        const row = document.createElement("div");
        row.className = "pie-other-row";
        const name = chartLabel(label);
        name.className = "pie-model";
        const value = document.createElement("span");
        value.className = "pie-value";
        value.textContent = `${formatCount(count)} · ${share(count)}`;
        row.append(name, value);
        rows.append(row);
      }
      details.append(rows);
      details.removeEventListener("toggle", showEntries);
    });
    legend.append(details);
  }
  if (!context) {
    canvas.hidden = true;
    empty.textContent = t("Your browser could not open the chart.");
    empty.hidden = false;
    return colors;
  }

  function draw() {
    frame = 0;
    const { width, height } = canvas.getBoundingClientRect();
    if (!width || !height) return;
    const ratio = window.devicePixelRatio || 1;
    const w = Math.round(width * ratio);
    const h = Math.round(height * ratio);
    if (canvas.width !== w) canvas.width = w;
    if (canvas.height !== h) canvas.height = h;
    context.setTransform(w / width, 0, 0, h / height, 0, 0);
    context.clearRect(0, 0, width, height);
    const x = width / 2;
    const y = height / 2;
    const radius = Math.min(x, y) - 6;
    if (radius < 1) return;
    const inner = radius * .69;
    geometry = { x, y, radius, inner };
    const style = getComputedStyle(canvas);
    let begin = 0;
    for (const [i, slice] of slices.entries()) {
      const size = radius + (active === i ? 3 : 0);
      context.beginPath();
      context.arc(x, y, size, startAngle + begin, startAngle + slice.end);
      context.arc(x, y, inner, startAngle + slice.end, startAngle + begin, true);
      context.closePath();
      context.fillStyle = style.getPropertyValue(slice.color).trim();
      context.globalAlpha = active === null || active === i ? 1 : .48;
      context.fill();
      begin = slice.end;
    }
    context.globalAlpha = 1;
    drawRingLabels(context, geometry, displayCount(total), metricLabel, style);
    positionTooltip();
  }

  function scheduleDraw() {
    if (context && !frame) frame = requestAnimationFrame(draw);
  }

  function inspectPointer(event) {
    if (!geometry) return;
    const rect = canvas.getBoundingClientRect();
    pointer = { x: event.clientX - rect.left, y: event.clientY - rect.top };
    const dx = pointer.x - geometry.x;
    const dy = pointer.y - geometry.y;
    const angle = (Math.atan2(dy, dx) - startAngle + fullCircle) % fullCircle;
    const index = slices.findIndex((slice) => angle < slice.end);
    const radius = geometry.radius + (active !== null && index === active ? 3 : 0);
    const distance = Math.hypot(dx, dy);
    select(distance >= geometry.inner && distance <= radius && index >= 0 ? index : null);
  }
  bindChartPointer(canvas, inspectPointer, () => select(null));
  canvas.addEventListener("focus", () => {
    if (canvas.matches(":focus-visible")) select(active ?? 0, true);
  });
  canvas.addEventListener("keydown", (event) => {
    pointer = null;
    const i = active ?? 0;
    let target;
    switch (event.key) {
      case "ArrowLeft": target = Math.max(0, i - 1); break;
      case "ArrowRight": target = Math.min(slices.length - 1, i + 1); break;
      case "Home": target = 0; break;
      case "End": target = slices.length - 1; break;
      case "Escape": target = null; break;
      default: return;
    }
    event.preventDefault();
    select(target, true);
  });
  if (typeof ResizeObserver !== "undefined") new ResizeObserver(scheduleDraw).observe(canvas);
  document.fonts.addEventListener("loadingdone", scheduleDraw);
  document.addEventListener("dashboardthemechange", scheduleDraw);
  window.addEventListener("resize", scheduleDraw);
  scheduleDraw();
  return colors;
}
