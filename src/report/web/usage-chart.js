(() => {
  const root = document.getElementById("usage-chart");
  if (!root) return;
  const { interval, axis, points, models } = JSON.parse(root.dataset.series);
  const { locale, t } = DashboardI18n;
  const integer = new Intl.NumberFormat(locale);
  const decimal = integer.formatToParts(1.1).find((part) => part.type === "decimal").value;
  const percent = new Intl.NumberFormat(locale, { style: "percent", minimumFractionDigits: 2, maximumFractionDigits: 2 });
  const axisPercent = new Intl.NumberFormat(locale, { style: "percent" });
  const axisDate = chartAxisDate(locale, axis);
  const rangeDate = new Intl.DateTimeFormat(locale, { dateStyle: "medium", timeStyle: "medium", hourCycle: "h23", timeZone: "UTC" });
  const intervalLabel = interval ? new Intl.NumberFormat(locale, {
    style: "unit", unit: interval.unit, unitDisplay: "long",
  }).format(interval.count) : "";

  const labels = points.map((point) => formatProxyTime(point.start, axisDate));
  function compactCount(value) {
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
  }
  mountUsagePie(root.querySelector('[data-chart="distribution"]'), models, compactCount);

  const metrics = {
    requests: { label: t("Requests"), color: "--chart-total" },
    total: { label: t("Total"), color: "--chart-total" },
    input: { label: t("Input"), color: "--chart-input", dash: [7, 3] },
    cache: { label: t("Cache"), color: "--chart-cache", dash: [3, 3] },
    output: { label: t("Output"), color: "--chart-output" },
    rate: { label: t("Cache hit rate"), color: "--chart-cache" },
  };
  const tokenKeys = ["total", "input", "cache", "output"];
  const preference = "codex-pass.usage-chart.token-lines";

  function cacheRate(hits, inputs) {
    // Keep weighted percentages exact to the two decimals shown in the readout.
    if (hits === null || inputs === null || BigInt(inputs) <= 0n) return null;
    const denominator = BigInt(inputs);
    return (BigInt(hits) * 10_000n + denominator / 2n) / denominator;
  }

  function seriesFor(key) {
    if (key === "rate") {
      let hits = 0n;
      let inputs = 0n;
      const values = points.map((point) => {
        const value = cacheRate(point.cacheHits, point.cacheInputs);
        if (value !== null) {
          hits += BigInt(point.cacheHits);
          inputs += BigInt(point.cacheInputs);
        }
        return value;
      });
      return { key, values, hasMeasurements: inputs > 0n, summary: cacheRate(hits, inputs) };
    }
    let sum = null;
    const values = points.map((point) => {
      const value = key === "requests" ? point.requests : point.tokens[key];
      if (value === null) return null;
      const count = BigInt(value);
      if (point.requests > 0) sum = (sum ?? 0n) + count;
      return count;
    });
    return { key, values, hasMeasurements: sum !== null, summary: sum };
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

  function mountLineChart(card) {
    const type = card.dataset.lineChart;
    const tokenChart = type === "tokens";
    const rateChart = type === "cache-rate";
    const keys = tokenChart ? tokenKeys : [rateChart ? "rate" : "requests"];
    const series = keys.map(seriesFor);
    if (tokenChart) {
      // Input and output may be reported in different intervals. Combine the
      // components once over the whole range, just as the backend does per bin.
      const input = series.find(({ key }) => key === "input").summary;
      const output = series.find(({ key }) => key === "output").summary;
      series.find(({ key }) => key === "total").summary =
        input === null || output === null ? null : input + output;
    }
    const canvas = card.querySelector("canvas");
    const empty = card.querySelector(".chart-empty");
    const readout = card.querySelector(".chart-readout");
    const checkboxes = Array.from(card.querySelectorAll('input[type="checkbox"]'));
    const context = canvas.getContext("2d");
    let visible = [];
    let scale = null;
    let active = null;
    let plot = null;
    let frame = 0;

    card.querySelector(".chart-interval").textContent = intervalLabel;
    if (tokenChart) {
      try {
        const saved = JSON.parse(sessionStorage.getItem(preference));
        if (Array.isArray(saved)) {
          for (const box of checkboxes) box.checked = saved.includes(box.value);
        }
      } catch {
        // Users can still toggle the legend when browser storage is unavailable.
      }
    }

    function updateReadout() {
      const parts = [active === null ? t("Selected range") :
        [points[active].start, points[active].end].map((at) => formatProxyTime(at, rangeDate, true)).join(" – ")];
      const exactParts = [...parts];
      for (const { key, values, summary } of visible) {
        const value = active === null ? summary : values[active];
        const exact = value === null
          ? (rateChart ? "—" : t("Unreported"))
          : (rateChart ? percent.format(Number(value) / 10000) : integer.format(value));
        const display = active === null && !rateChart && value !== null ? compactCount(value) : exact;
        parts.push(metrics[key].label + " " + display);
        exactParts.push(metrics[key].label + " " + exact);
      }
      readout.textContent = parts.join(" · ");
      readout.title = exactParts.join(" · ");
      readout.setAttribute("aria-label", readout.title);
    }

    function refresh() {
      const checked = checkboxes.filter((box) => box.checked).map((box) => box.value);
      visible = series.filter(({ key }) => !tokenChart || checked.includes(key));
      let message = "";
      if (!points.length) message = "No requests match these filters.";
      else if (!context) message = "Your browser could not open the chart.";
      else if (!visible.length) message = "Select a token line to view the chart.";
      else if (visible.every(({ hasMeasurements }) => !hasMeasurements)) {
        if (rateChart) message = "No requests reported both cache and positive input counts.";
        else if (visible.length === 1 && visible[0].key === "total") {
          message = "No interval reported both input and output tokens.";
        } else message = "No values reported for the selected token lines.";
      }
      empty.textContent = message ? t(message) : "";
      empty.hidden = !message;
      canvas.hidden = Boolean(message);
      active = null;
      plot = null;
      readout.hidden = !context || !visible.some(({ summary }) => summary !== null);
      if (!readout.hidden) updateReadout();
      if (message) return;
      scale = tickScale(visible, rateChart);
      if (tokenChart) {
        canvas.setAttribute("aria-label", t("Token usage over time: {lines}", {
          lines: new Intl.ListFormat(locale, { type: "unit" }).format(visible.map(({ key }) => metrics[key].label)),
        }));
      }
      scheduleDraw();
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
      context.font = `12px ${style.fontFamily}`;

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
      const bottom = height - 30;
      if (right <= left || bottom <= top) return;
      plot = { left, right, top, bottom };
      const xOf = (i) => points.length === 1 ? (left + right) / 2 : left + (right - left) * i / (points.length - 1);
      const yOf = (v) => bottom - (bottom - top) * Number(v - min) / Number(span);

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

      for (const { key, values } of visible) {
        const color = colorOf(metrics[key].color);
        const { dash } = metrics[key];
        // Treat missing measurements as breaks. A solitary measurement remains visible as a dot.
        const path = new Path2D();
        const isolated = [];
        let connected = false;
        for (const [i, value] of values.entries()) {
          if (value === null) {
            connected = false;
            continue;
          }
          const x = xOf(i);
          const y = yOf(value);
          if (connected) path.lineTo(x, y);
          else {
            path.moveTo(x, y);
            if (i === values.length - 1 || values[i + 1] === null) isolated.push(i);
          }
          connected = true;
        }

        if (key === "requests" && values.length > 1) {
          const area = new Path2D(path);
          area.lineTo(xOf(values.length - 1), bottom);
          area.lineTo(xOf(0), bottom);
          area.closePath();
          const shade = context.createLinearGradient(0, top, 0, bottom);
          shade.addColorStop(0, color + "23");
          shade.addColorStop(1, color + "04");
          context.fillStyle = shade;
          context.fill(area);
        }
        context.strokeStyle = color;
        context.lineWidth = key === "total" ? 3 : 2.4;
        context.lineJoin = "round";
        context.lineCap = "round";
        context.setLineDash(dash ?? []);
        context.stroke(path);
        context.setLineDash([]);

        const dots = points.length <= 14 ? values.keys() : isolated;
        context.fillStyle = color;
        for (const i of dots) {
          if (values[i] === null || i === active) continue;
          context.beginPath();
          context.arc(xOf(i), yOf(values[i]), 2.6, 0, 2 * Math.PI);
          context.fill();
        }
      }
      if (active !== null) {
        for (const { key, values } of visible) {
          if (values[active] === null) continue;
          context.fillStyle = colorOf(metrics[key].color);
          context.strokeStyle = colorOf("--chart-marker-stroke");
          context.lineWidth = 1.8;
          context.beginPath();
          context.arc(xOf(active), yOf(values[active]), 4.5, 0, 2 * Math.PI);
          context.fill();
          context.stroke();
        }
      }

      const labelWidths = labels.map((label) => context.measureText(label).width);
      const labelCount = Math.min(points.length,
        Math.max(1, Math.floor((right - left) / (Math.max(...labelWidths) + 12))));
      const lastLabelLeft = right - labelWidths.at(-1);
      let previousEnd = -Infinity;
      context.fillStyle = colorOf("--chart-axis-text");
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

    function inspect(index) {
      if (index === active) return;
      active = index;
      updateReadout();
      scheduleDraw();
    }

    function inspectPointer(event) {
      if (!plot) return;
      readout.setAttribute("aria-live", "off");
      const rect = canvas.getBoundingClientRect();
      const x = event.clientX - rect.left;
      const y = event.clientY - rect.top;
      if (x < plot.left - 4 || x > plot.right + 4 || y < plot.top - 4 || y > plot.bottom + 4) {
        inspect(null);
        return;
      }
      const fraction = Math.max(0, Math.min(1, (x - plot.left) / (plot.right - plot.left)));
      inspect(Math.round(fraction * (points.length - 1)));
    }

    canvas.addEventListener("pointermove", inspectPointer);
    canvas.addEventListener("pointerdown", inspectPointer);
    canvas.addEventListener("pointerleave", (event) => {
      if (event.pointerType === "mouse" && document.activeElement !== canvas) inspect(null);
    });
    canvas.addEventListener("focus", () => {
      if (canvas.matches(":focus-visible")) readout.setAttribute("aria-live", "polite");
      inspect(active ?? 0);
    });
    canvas.addEventListener("blur", () => {
      readout.setAttribute("aria-live", "off");
      inspect(null);
    });
    canvas.addEventListener("keydown", (event) => {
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
      readout.setAttribute("aria-live", "polite");
      inspect(index === null ? null : Math.max(0, Math.min(index, points.length - 1)));
    });
    for (const box of checkboxes) {
      box.addEventListener("change", () => {
        try {
          sessionStorage.setItem(preference, JSON.stringify(checkboxes.filter((c) => c.checked).map((c) => c.value)));
        } catch {
          // The legend is usable without persistence.
        }
        refresh();
      });
    }
    if (typeof ResizeObserver !== "undefined") new ResizeObserver(scheduleDraw).observe(canvas);
    document.fonts.addEventListener("loadingdone", scheduleDraw);
    document.addEventListener("dashboardthemechange", scheduleDraw);
    window.addEventListener("resize", scheduleDraw);
    refresh();
  }

  root.querySelectorAll("[data-line-chart]").forEach(mountLineChart);
})();
