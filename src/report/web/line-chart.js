function compactChartCount(locale) {
  const decimal = new Intl.NumberFormat(locale).formatToParts(1.1).find((part) => part.type === "decimal").value;
  return (value) => {
    const magnitude = value < 0n ? -value : value;
    if (magnitude < 1000n) return value.toString();
    let divisor = 1000n;
    for (const unit of ["K", "M", "B"]) {
      const hundredths = (magnitude * 100n + divisor / 2n) / divisor;
      if (hundredths < 100_000n || unit === "B") {
        const fraction = String(hundredths % 100n).padStart(2, "0");
        return (value < 0n ? "-" : "") + (hundredths / 100n) + decimal + fraction + unit;
      }
      divisor *= 1000n;
    }
  };
}

function cacheRateSeries(counts) {
  let totalHits = 0n;
  let totalInputs = 0n;
  // Keep weighted percentages exact to the two decimals shown in the readout.
  const rate = (hits, inputs) => (hits * 10_000n + inputs / 2n) / inputs;
  const values = counts.map((pair) => {
    if (!pair) return null;
    const [hits, inputs] = pair;
    if (hits === null || inputs === null) return null;
    const numerator = BigInt(hits);
    const denominator = BigInt(inputs);
    if (denominator <= 0n) return null;
    totalHits += numerator;
    totalInputs += denominator;
    return rate(numerator, denominator);
  });
  return { values, summary: totalInputs > 0n ? rate(totalHits, totalInputs) : null };
}

function tickScale(visible, rateChart) {
  if (rateChart) return { min: 0n, step: 2500n, count: 4 };
  let min = 0n;
  let max = 0n;
  for (const { values } of visible) {
    for (const value of values) {
      if (value === null) continue;
      if (value > max) max = value;
      if (value < min) min = value;
    }
  }
  const target = (max - min + 3n) / 4n;
  const magnitude = 10n ** BigInt(target.toString().length - 1);
  const step = [1n, 2n, 5n, 10n].map((m) => m * magnitude).find((n) => n >= target);
  const lo = -((-min + step - 1n) / step);
  const hi = (max + step - 1n) / step;
  return { min: lo * step, step, count: Math.max(1, Number(hi - lo)) };
}

function mountLineChart(card, {
  axis, interval, points, rateChart = false, compactTooltip = false, showSwatches = false, scrollTooltip = false,
}) {
  const { locale, t } = DashboardI18n;
  const integer = new Intl.NumberFormat(locale);
  const compactCount = compactChartCount(locale);
  const percent = new Intl.NumberFormat(locale, { style: "percent", minimumFractionDigits: 2, maximumFractionDigits: 2 });
  const axisPercent = new Intl.NumberFormat(locale, { style: "percent" });
  const axisDate = chartAxisDate(locale, axis);
  const labels = points.map(({ start }) => formatProxyTime(start, axisDate));
  const compactLabels = compactChartAxis(locale, axis, points.map(({ start }) => start));
  card.querySelector(".chart-interval").textContent = interval ? new Intl.NumberFormat(locale, {
    style: "unit", unit: interval.unit, unitDisplay: "long",
  }).format(interval.count) : "";

  const canvas = card.querySelector("canvas");
  const empty = card.querySelector(".chart-empty");
  const readout = card.querySelector(".chart-readout");
  const context = canvas.getContext("2d");
  const tooltip = chartTooltip(card, { scrollable: scrollTooltip });
  let visible = [];
  let scale = null;
  let active = null;
  let plot = null;
  let frame = 0;
  let pointerY = null;

  function labelOf(value, compact) {
    if (value === null) return t("No data");
    if (rateChart) return percent.format(Number(value) / 10000);
    return compact ? compactCount(value) : integer.format(value);
  }

  function updateReadout() {
    const selection = document.createElement("span");
    selection.className = "chart-selection";
    selection.textContent = t("Selected range");
    readout.replaceChildren(selection);
    for (const { label, color, summary, ink } of visible) {
      const stat = chartStat(label, labelOf(summary, true), color, showSwatches);
      if (ink) stat.style.setProperty("--stat-ink", "var(" + ink + ")");
      stat.title = labelOf(summary, false);
      readout.append(stat);
    }
  }

  function setSeries(next, message, label) {
    visible = next;
    if (!context && points.length) message = "Your browser could not open the chart.";
    empty.textContent = message ? t(message) : "";
    empty.hidden = !message;
    canvas.hidden = Boolean(message);
    plot = null;
    if (readout) {
      readout.hidden = !context || !visible.some(({ summary }) => summary !== null);
      if (!readout.hidden) updateReadout();
    }
    if (message) {
      active = pointerY = null;
      tooltip.hide();
      return;
    }
    scale = tickScale(visible, rateChart);
    if (label) canvas.setAttribute("aria-label", label);
    if (active === null) scheduleDraw();
    else inspect(active, true);
  }

  function draw() {
    frame = 0;
    if (canvas.hidden) return;
    const { width, height } = canvas.getBoundingClientRect();
    if (!width || !height) return;
    const ratio = window.devicePixelRatio || 1;
    const pixelsWide = Math.round(width * ratio);
    const pixelsTall = Math.round(height * ratio);
    if (canvas.width !== pixelsWide) canvas.width = pixelsWide;
    if (canvas.height !== pixelsTall) canvas.height = pixelsTall;
    context.setTransform(pixelsWide / width, 0, 0, pixelsTall / height, 0, 0);
    context.clearRect(0, 0, width, height);
    const style = getComputedStyle(canvas);
    const colorOf = (name) => style.getPropertyValue(name).trim();
    const compactAxis = mobileDashboard.matches;
    context.font = `${compactAxis ? 10 : 11}px ${style.fontFamily}`;

    const { min, step, count } = scale;
    const span = step * BigInt(count);
    const ticks = Array.from({ length: count + 1 }, (_, i) => {
      const value = min + step * BigInt(i);
      return rateChart ? axisPercent.format(Number(value) / 10000) : compactCount(value);
    });
    const tickWidth = Math.min(width * 0.37, Math.ceil(Math.max(...ticks.map((t) => context.measureText(t).width))));
    const left = tickWidth + 12;
    const right = width - 6;
    const top = 12;
    const bottom = height - (compactAxis && axis === "dateTime" ? 30 : 18);
    if (right <= left || bottom <= top) return;
    const xOf = (i) => points.length === 1 ? (left + right) / 2 : left + (right - left) * i / (points.length - 1);
    const yOf = (v) => bottom - (bottom - top) * Number(v - min) / Number(span);
    plot = { left, right, top, bottom, xOf };

    context.textAlign = "right";
    context.textBaseline = "middle";
    for (const [i, label] of ticks.entries()) {
      const y = bottom - (bottom - top) * i / count;
      context.fillStyle = colorOf("--chart-axis-text");
      context.fillText(label, left - 7, y, tickWidth);
      context.fillStyle = colorOf(min + step * BigInt(i) === 0n ? "--chart-baseline" : "--chart-grid");
      context.fillRect(left, y, right - left, 1);
    }

    if (active !== null) {
      context.strokeStyle = colorOf("--chart-crosshair");
      context.lineWidth = 1;
      context.setLineDash([3, 4]);
      context.beginPath();
      context.moveTo(xOf(active), top);
      context.lineTo(xOf(active), bottom);
      context.stroke();
      context.setLineDash([]);
    }

    for (const { color: themeColor, values, fill, lineWidth = 2 } of visible) {
      const color = colorOf(themeColor);
      // Treat missing measurements as breaks. A solitary measurement remains visible as a dot.
      const path = new Path2D();
      const area = fill ? new Path2D() : null;
      const isolated = [];
      let connected = false;
      for (const [i, value] of values.entries()) {
        if (value === null) {
          connected = false;
          continue;
        }
        const x = xOf(i);
        const y = yOf(value);
        const last = i === values.length - 1 || values[i + 1] === null;
        if (connected) path.lineTo(x, y);
        else {
          path.moveTo(x, y);
          area?.moveTo(x, bottom);
          if (last) isolated.push(i);
        }
        if (area) {
          area.lineTo(x, y);
          if (last) {
            area.lineTo(x, bottom);
            area.closePath();
          }
        }
        connected = true;
      }

      if (area) {
        context.globalAlpha = .10;
        context.fillStyle = color;
        context.fill(area);
        context.globalAlpha = 1;
      }
      context.strokeStyle = color;
      context.lineWidth = lineWidth;
      context.lineJoin = "round";
      context.lineCap = "round";
      context.stroke(path);

      context.fillStyle = color;
      for (const i of isolated) {
        if (values[i] === null || i === active) continue;
        context.beginPath();
        context.arc(xOf(i), yOf(values[i]), 2.6, 0, 2 * Math.PI);
        context.fill();
      }
    }
    if (active !== null) {
      for (const { color, values } of visible) {
        if (values[active] === null) continue;
        context.fillStyle = colorOf(color);
        context.strokeStyle = colorOf("--chart-marker-stroke");
        context.lineWidth = 1.8;
        context.beginPath();
        context.arc(xOf(active), yOf(values[active]), 4.5, 0, 2 * Math.PI);
        context.fill();
        context.stroke();
      }
      tooltip.move(canvas, xOf(active), pointerY ?? (top + bottom) / 2);
    }

    context.fillStyle = colorOf("--chart-axis-text");
    if (compactAxis) {
      drawCompactChartAxis(context, compactLabels, xOf, { width, left, right, bottom });
      return;
    }
    const labelWidths = labels.map((label) => context.measureText(label).width);
    const labelCount = Math.min(points.length,
      Math.max(1, Math.floor((right - left) / (Math.max(...labelWidths) + 12))));
    const lastLabelLeft = right - labelWidths.at(-1);
    let previousEnd = -Infinity;
    context.textBaseline = "top";
    context.textAlign = "center";
    for (let i = 0; i < labelCount; i++) {
      const index = labelCount === 1 ? 0 : Math.round(i * (points.length - 1) / (labelCount - 1));
      const label = labels[index];
      const half = labelWidths[index] / 2;
      const x = Math.max(left + half, Math.min(xOf(index), right - half));
      // Clamping the end labels can bring their neighbors too close in a narrow card.
      if (x - half < previousEnd + 9) continue;
      if (i > 0 && i < labelCount - 1 && x + half + 9 > lastLabelLeft) continue;
      context.fillText(label, x, bottom + 8, right - left);
      previousEnd = x + half;
    }
  }

  function scheduleDraw() {
    if (!frame) frame = requestAnimationFrame(draw);
  }

  function inspect(index, announce = false) {
    if (index === active && !announce) {
      if (index !== null && plot) tooltip.move(canvas, plot.xOf(index), pointerY ?? (plot.top + plot.bottom) / 2);
      return;
    }
    active = index;
    if (active === null) tooltip.hide();
    else {
      const { start, end } = points[active];
      const rows = visible.map(({ label, values, color }) => [label, labelOf(values[active], compactTooltip), color]);
      tooltip.show(chartRangeLabel(start, end, locale, axis), rows, null, announce);
    }
    scheduleDraw();
  }

  function inspectPointer(event, dragging = false) {
    if (!plot) return;
    const rect = canvas.getBoundingClientRect();
    const x = event.clientX - rect.left;
    const y = event.clientY - rect.top;
    if (!dragging && (x < plot.left - 4 || x > plot.right + 4 || y < plot.top - 4 || y > plot.bottom + 4)) {
      if (event.type !== "pointermove") inspect(null);
      return;
    }
    pointerY = Math.max(plot.top, Math.min(plot.bottom, y));
    const fraction = Math.max(0, Math.min(1, (x - plot.left) / (plot.right - plot.left)));
    inspect(Math.round(fraction * (points.length - 1)));
  }

  bindChartPointer(canvas, inspectPointer, () => inspect(null), true);
  tooltip.panel.addEventListener("keydown", (event) => {
    if (event.key !== "Escape") return;
    event.preventDefault();
    canvas.focus({ preventScroll: true });
    inspect(null);
  });
  canvas.addEventListener("focus", () => {
    if (canvas.matches(":focus-visible") && plot) inspect(active ?? 0, true);
  });
  canvas.addEventListener("keydown", (event) => {
    if (canvas.hidden) return;
    let index = active ?? 0;
    switch (event.key) {
      case "ArrowLeft": index--; break;
      case "ArrowRight": index++; break;
      case "Home": index = 0; break;
      case "End": index = points.length - 1; break;
      case "Escape": index = null; break;
      default: return;
    }
    event.preventDefault();
    pointerY = null;
    inspect(index === null ? null : Math.max(0, Math.min(index, points.length - 1)), true);
  });
  if (typeof ResizeObserver !== "undefined") new ResizeObserver(scheduleDraw).observe(canvas);
  document.fonts.addEventListener("loadingdone", scheduleDraw);
  document.addEventListener("dashboardthemechange", scheduleDraw);
  window.addEventListener("resize", scheduleDraw);
  return setSeries;
}
