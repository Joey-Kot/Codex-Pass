function mountUsagePie(card, models, compactCount) {
  const canvas = card.querySelector("canvas");
  const legend = card.querySelector(".pie-legend");
  const readout = card.querySelector(".chart-readout");
  const empty = card.querySelector(".chart-empty");
  const context = canvas.getContext("2d");
  const { locale, t } = DashboardI18n;
  const integer = new Intl.NumberFormat(locale);
  const percent = new Intl.NumberFormat(locale, { style: "percent", maximumFractionDigits: 2 });
  const fullCircle = 2 * Math.PI;
  const startAngle = -Math.PI / 2;
  const maxSlices = 8;
  const entries = models.map(({ name, requests }) => ({
    name,
    count: BigInt(requests),
  }));
  const total = entries.reduce((sum, entry) => sum + entry.count, 0n);
  if (total === 0n) {
    canvas.hidden = legend.hidden = readout.hidden = true;
    empty.textContent = t("No requests match these filters.");
    empty.hidden = false;
    return;
  }

  // The server sends models ranked by count. Keep small slices readable and
  // retain the full breakdown for the models grouped in the final slice.
  const remaining = entries.length > maxSlices ? entries.slice(maxSlices - 1) : [];
  const slices = remaining.length ? entries.slice(0, maxSlices - 1) : entries.slice();
  if (remaining.length) {
    slices.push({
      name: t("Other models"),
      count: remaining.reduce((sum, entry) => sum + entry.count, 0n),
    });
  }
  let cumulative = 0n;
  const colors = new Map();
  for (const [i, slice] of slices.entries()) {
    cumulative += slice.count;
    slice.end = Number(cumulative) / Number(total) * fullCircle;
    slice.color = remaining.length && i === slices.length - 1 ? "--chart-pie-other" : "--chart-pie-" + (i + 1);
    colors.set(slice.name, slice.color);
    if (slice.name === "(unknown)") slice.name = t("(unknown)");
  }
  for (const dot of document.querySelectorAll(".usage-results .model-dot")) {
    const color = colors.get(dot.dataset.model);
    if (color) dot.style.setProperty("--swatch", "var(" + color + ")");
  }

  function share(count) {
    const hundredths = (count * 10000n + total / 2n) / total;
    if (count > 0n && hundredths === 0n) return "<" + percent.format(0.0001);
    if (count < total && hundredths === 10000n) return ">" + percent.format(0.9999);
    return percent.format(Number(hundredths) / 10000);
  }

  function requestCount(count, format = integer.format) {
    return t(count === 1n ? "{n} request" : "{n} requests", { n: format(count) });
  }

  function description(slice) {
    return `${slice.name} · ${requestCount(slice.count)} · ${share(slice.count)}`;
  }

  const modelsLabel = t(entries.length === 1 ? "{n} model" : "{n} models", { n: integer.format(entries.length) });
  const summary = `${requestCount(total, compactCount)} · ${modelsLabel}`;
  const exactSummary = `${requestCount(total)} · ${modelsLabel}`;
  readout.textContent = summary;
  readout.title = exactSummary;
  readout.setAttribute("aria-label", exactSummary);
  canvas.setAttribute("aria-label", t("Requests by model. {summary}", { summary: exactSummary }));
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
      tooltip.show(slice.name, [[t("Requests"), integer.format(slice.count)], [t("Share"), share(slice.count)]], slice.color, announce);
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
    const swatch = chartSwatch(slice.color);
    swatch.classList.add("pie-swatch");
    const name = document.createElement("span");
    name.className = "pie-model";
    name.textContent = slice.name;
    const value = document.createElement("span");
    value.className = "pie-value";
    value.textContent = share(slice.count);
    button.append(swatch, name, value);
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
    toggle.textContent = t("View {n} other models", { n: integer.format(remaining.length) });
    details.append(toggle);
    // Defer the long tail's DOM until a reader opens its breakdown.
    details.addEventListener("toggle", function showModels() {
      if (!details.open) return;
      const rows = document.createDocumentFragment();
      for (const model of remaining) {
        const row = document.createElement("div");
        row.className = "pie-other-row";
        const name = document.createElement("span");
        name.className = "pie-model";
        name.textContent = model.name === "(unknown)" ? t("(unknown)") : model.name;
        const value = document.createElement("span");
        value.className = "pie-value";
        value.textContent = `${requestCount(model.count)} · ${share(model.count)}`;
        row.append(name, value);
        rows.append(row);
      }
      details.append(rows);
      details.removeEventListener("toggle", showModels);
    });
    legend.append(details);
  }
  if (!context) {
    canvas.hidden = true;
    empty.textContent = t("Your browser could not open the chart.");
    empty.hidden = false;
    return;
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
    drawRingLabels(context, geometry, compactCount(total), t("Requests"), style);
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
}
