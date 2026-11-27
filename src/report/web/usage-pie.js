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
    name: name === "(unknown)" ? t("(unknown)") : name,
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
  for (const [i, slice] of slices.entries()) {
    cumulative += slice.count;
    slice.end = Number(cumulative) / Number(total) * fullCircle;
    slice.color = remaining.length && i === slices.length - 1 ? "--chart-pie-other" : "--chart-pie-" + (i + 1);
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
  let active = null;
  let geometry = null;
  let frame = 0;

  function select(index, announce = false) {
    readout.setAttribute("aria-live", announce ? "polite" : "off");
    if (index === active) return;
    if (active !== null) buttons[active].removeAttribute("aria-current");
    active = index;
    if (index !== null) buttons[index].setAttribute("aria-current", "true");
    readout.textContent = index === null ? summary : description(slices[index]);
    readout.title = index === null ? exactSummary : readout.textContent;
    readout.setAttribute("aria-label", readout.title);
    scheduleDraw();
  }

  for (const [i, slice] of slices.entries()) {
    const button = document.createElement("button");
    button.type = "button";
    button.className = "pie-entry";
    button.setAttribute("aria-label", description(slice));
    const swatch = document.createElement("span");
    swatch.className = "pie-swatch";
    swatch.setAttribute("aria-hidden", "true");
    swatch.style.backgroundColor = `var(${slice.color})`;
    const name = document.createElement("span");
    name.className = "pie-model";
    name.textContent = slice.name;
    const value = document.createElement("span");
    value.className = "pie-value";
    value.textContent = share(slice.count);
    button.append(swatch, name, value);
    button.addEventListener("pointerenter", () => select(i));
    button.addEventListener("pointerleave", (event) => {
      if (event.pointerType === "mouse" && document.activeElement !== button) select(null);
    });
    button.addEventListener("focus", () => select(i, button.matches(":focus-visible")));
    button.addEventListener("blur", () => select(null));
    button.addEventListener("click", () => select(i, true));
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
        name.textContent = model.name;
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
    geometry = { x, y, radius };
    const style = getComputedStyle(canvas);
    context.font = `600 12px ${style.fontFamily}`;
    context.textAlign = "center";
    context.textBaseline = "middle";
    let begin = 0;
    for (const [i, slice] of slices.entries()) {
      const span = slice.end - begin;
      const size = radius + (active === i ? 3 : 0);
      context.beginPath();
      if (slices.length > 1) context.moveTo(x, y);
      context.arc(x, y, size, startAngle + begin, startAngle + slice.end);
      context.closePath();
      context.fillStyle = style.getPropertyValue(slice.color).trim();
      context.fill();
      if (slices.length > 1 && radius * span > 3) {
        context.strokeStyle = style.getPropertyValue("--chart-marker-stroke").trim();
        context.lineWidth = 1.5;
        context.stroke();
      }

      const label = share(slice.count);
      const distance = slices.length === 1 ? 0 : radius * 0.65;
      const room = 2 * distance * Math.sin(Math.min(Math.PI, span) / 2);
      if (slices.length === 1 || (span > 0.32 && room > context.measureText(label).width + 8)) {
        const angle = startAngle + begin + span / 2;
        context.fillStyle = style.getPropertyValue("--chart-pie-label").trim();
        context.fillText(label, x + Math.cos(angle) * distance, y + Math.sin(angle) * distance);
      }
      begin = slice.end;
    }
  }

  function scheduleDraw() {
    if (context && !frame) frame = requestAnimationFrame(draw);
  }

  function inspectPointer(event) {
    if (!geometry) return;
    const rect = canvas.getBoundingClientRect();
    const dx = event.clientX - rect.left - geometry.x;
    const dy = event.clientY - rect.top - geometry.y;
    const angle = (Math.atan2(dy, dx) - startAngle + fullCircle) % fullCircle;
    const index = slices.findIndex((slice) => angle < slice.end);
    const radius = geometry.radius + (active !== null && index === active ? 3 : 0);
    select(Math.hypot(dx, dy) <= radius && index >= 0 ? index : null);
  }
  canvas.addEventListener("pointermove", inspectPointer);
  canvas.addEventListener("pointerdown", inspectPointer);
  canvas.addEventListener("pointerleave", (event) => {
    if (event.pointerType === "mouse") select(null);
  });
  canvas.addEventListener("focus", () => {
    if (canvas.matches(":focus-visible")) select(active ?? 0, true);
  });
  canvas.addEventListener("blur", () => select(null));
  canvas.addEventListener("keydown", (event) => {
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
