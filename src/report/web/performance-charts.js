(() => {
  const report = document.getElementById("performance-report");
  if (!report) return;
  const { buckets, axis, overall, models } = JSON.parse(report.dataset.series);
  const { locale, t } = DashboardI18n;
  const integer = new Intl.NumberFormat(locale);
  const percent = new Intl.NumberFormat(locale, {
    style: "percent", minimumFractionDigits: 2, maximumFractionDigits: 2,
  });
  const tickPercent = new Intl.NumberFormat(locale, { style: "percent" });
  const rangeDate = new Intl.DateTimeFormat(locale, {
    dateStyle: "medium", timeStyle: "medium", hourCycle: "h23", timeZone: "UTC",
  });
  const axisDate = chartAxisDate(locale, axis);
  const labels = buckets.map(bucket => formatProxyTime(bucket.start, axisDate));
  const outcomes = [
    { key: "success", label: t("Succeeded"), rate: t("Success rate"), color: "--positive", dash: [] },
    { key: "failure", label: t("Failed"), rate: t("Failure rate"), color: "--negative", dash: [7, 3] },
    { key: "canceled", label: t("Canceled"), rate: t("Cancellation rate"), color: "--warning", dash: [2, 3] },
  ];
  const zero = [0, 0, 0];
  const fullCircle = 2 * Math.PI;
  function total([success, failure, canceled]) { return success + failure + canceled; }
  function rates(counts) {
    const [success, failure, canceled] = counts;
    const decided = success + failure;
    const finished = decided + canceled;
    return [decided ? success / decided : null, decided ? failure / decided : null,
      finished ? canceled / finished : null];
  }
  function rateLabel(value) { return value === null ? "—" : percent.format(value); }
  function requests(count) {
    return t(count === 1 ? "{n} request" : "{n} requests", { n: integer.format(count) });
  }

  // The two chart pairs live for the page's lifetime. Opening another model only swaps its series.
  function chartPair(group, scope) {
    const pie = group.querySelector("canvas[data-pie]");
    const trend = group.querySelector("canvas[data-trend]");
    const slices = pie.closest("article");
    const lines = trend.closest("article");
    const pieLegend = slices.querySelector("[data-pie-legend]");
    const trendLegend = lines.querySelector("[data-trend-legend]");
    const pieReadout = slices.querySelector(".chart-readout");
    const lineReadout = lines.querySelector(".chart-readout");
    const pieContext = pie.getContext("2d");
    const lineContext = trend.getContext("2d");
    let series = null;
    let activeSlice = null;
    let activeBucket = null;
    let ring = null;
    let plot = null;
    let frame = 0;

    function legendItem(list, outcome, label) {
      const item = document.createElement("li");
      item.className = "perf-legend-item";
      item.dataset.outcome = outcome.key;
      const swatch = document.createElement("span");
      swatch.className = "perf-swatch";
      swatch.setAttribute("aria-hidden", "true");
      const name = document.createElement("span");
      name.className = "perf-legend-label";
      name.textContent = label;
      item.append(swatch, name);
      list.append(item);
      return item;
    }
    const pieValues = outcomes.map(outcome => {
      const item = legendItem(pieLegend, outcome, outcome.label);
      const value = document.createElement("span");
      value.className = "perf-legend-value";
      item.append(value);
      legendItem(trendLegend, outcome, outcome.rate);
      return value;
    });

    function describe(canvas, readout, kind) {
      readout.id = scope + "-" + kind + "-readout";
      canvas.setAttribute("aria-describedby", [canvas.getAttribute("aria-describedby"), readout.id].filter(Boolean).join(" "));
    }
    describe(pie, pieReadout, "pie");
    describe(trend, lineReadout, "trend");

    function updateReadouts() {
      const completed = total(series.totals);
      if (activeSlice === null) {
        pieReadout.textContent = requests(completed);
      } else {
        const count = series.totals[activeSlice];
        pieReadout.textContent = [outcomes[activeSlice].label, requests(count), percent.format(count / completed)].join(" · ");
      }
      const selected = activeBucket === null ? series.totals : series.points[activeBucket] ?? zero;
      const values = rates(selected);
      const bucket = buckets[activeBucket];
      const range = activeBucket === null ? t("Selected range") : [bucket.start, bucket.end]
        .map(at => formatProxyTime(at, rangeDate, true)).join(" – ");
      lineReadout.textContent = [range, ...outcomes.map((item, i) => item.rate + " " + rateLabel(values[i]))].join(" · ");
    }

    function setSeries(next) {
      series = next;
      const completed = total(series.totals);
      activeSlice = activeBucket = ring = plot = null;
      for (const [canvas, context, card, legend, readout] of [
        [pie, pieContext, slices, pieLegend, pieReadout], [trend, lineContext, lines, trendLegend, lineReadout],
      ]) {
        const empty = card.querySelector(".chart-empty");
        empty.textContent = t(completed ? "Your browser could not open the chart." : "No completed requests in this time range.");
        canvas.hidden = !completed || !context;
        empty.hidden = !canvas.hidden;
        legend.hidden = readout.hidden = !completed;
        readout.setAttribute("aria-live", "off");
      }
      if (completed) {
        for (const [i, value] of pieValues.entries()) {
          const count = series.totals[i];
          value.textContent = integer.format(count) + " · " + percent.format(count / completed);
        }
        updateReadouts();
      }
      schedule();
    }

    function prepare(canvas, ctx) {
      if (!ctx || canvas.hidden) return null;
      const { width, height } = canvas.getBoundingClientRect();
      if (width < 1 || height < 1) return null;
      const dpr = window.devicePixelRatio || 1;
      const w = Math.round(width * dpr);
      const h = Math.round(height * dpr);
      if (canvas.width !== w) canvas.width = w;
      if (canvas.height !== h) canvas.height = h;
      ctx.setTransform(w / width, 0, 0, h / height, 0, 0);
      ctx.clearRect(0, 0, width, height);
      const style = getComputedStyle(canvas);
      return { width, height, style, color: name => style.getPropertyValue(name).trim() };
    }

    function drawPie() {
      const box = prepare(pie, pieContext);
      if (!box) return;
      const { width, height, style, color } = box;
      const radius = Math.max(1, Math.min(width, height) / 2 - 6);
      const inner = radius * 0.64;
      const x = width / 2;
      const y = height / 2;
      ring = { x, y, radius, inner };
      const completed = total(series.totals);
      let start = -Math.PI / 2;
      for (const [i, count] of series.totals.entries()) {
        if (!count) continue;
        const end = start + fullCircle * count / completed;
        pieContext.beginPath();
        pieContext.arc(x, y, radius + (i === activeSlice ? 3 : 0), start, end);
        pieContext.arc(x, y, inner, end, start, true);
        pieContext.closePath();
        pieContext.fillStyle = color(outcomes[i].color);
        pieContext.fill();
        if (count < completed) {
          pieContext.strokeStyle = color("--chart-marker-stroke");
          pieContext.lineWidth = 1.5;
          pieContext.stroke();
        }
        start = end;
      }
      pieContext.textAlign = "center";
      pieContext.textBaseline = "middle";
      pieContext.fillStyle = color("--ink");
      pieContext.font = `650 ${Math.round(Math.min(27, radius * 0.42))}px ${style.fontFamily}`;
      const center = activeSlice === null ? integer.format(completed) : percent.format(series.totals[activeSlice] / completed);
      pieContext.fillText(center, x, y - 8, inner * 1.75);
      pieContext.font = `12px ${style.fontFamily}`;
      pieContext.fillStyle = color("--chart-axis-text");
      pieContext.fillText(activeSlice === null ? t("Requests") : outcomes[activeSlice].label, x, y + 14, inner * 1.75);
    }

    function drawTrend() {
      const box = prepare(trend, lineContext);
      if (!box || !buckets.length) return;
      const { width, height, style, color } = box;
      lineContext.font = `12px ${style.fontFamily}`;
      const left = Math.ceil(lineContext.measureText(tickPercent.format(1)).width) + 9;
      const right = width - 8;
      const top = 10;
      const bottom = height - 27;
      if (left >= right || top >= bottom) return;
      plot = { left, right, top, bottom };
      const x = i => buckets.length === 1 ? (left + right) / 2 : left + i / (buckets.length - 1) * (right - left);
      const y = rate => bottom - rate * (bottom - top);
      lineContext.textAlign = "right";
      lineContext.textBaseline = "middle";
      for (const rate of [0, .25, .5, .75, 1]) {
        lineContext.fillStyle = color("--chart-axis-text");
        lineContext.fillText(tickPercent.format(rate), left - 6, y(rate));
        lineContext.fillStyle = color(rate === 0 ? "--chart-baseline" : "--chart-grid");
        lineContext.fillRect(left, y(rate), right - left, 1);
      }
      lineContext.textBaseline = "top";
      lineContext.fillStyle = color("--chart-axis-text");
      const widths = labels.map(label => Math.min(right - left, lineContext.measureText(label).width));
      const last = labels.length - 1;
      const gap = 10;
      lineContext.textAlign = "left";
      let previousEnd = -Infinity;
      for (let i = 0; i <= last; i++) {
        const labelLeft = Math.max(left, Math.min(right - widths[i], x(i) - widths[i] / 2));
        const labelEnd = labelLeft + widths[i];
        if (labelLeft < previousEnd + gap) continue;
        // Keep room for the last label, whose right edge is flush with the plot.
        if (i > 0 && i < last && labelEnd + gap > right - widths[last]) continue;
        lineContext.fillText(labels[i], labelLeft, bottom + 6, right - left);
        previousEnd = labelEnd;
      }
      if (activeBucket !== null) {
        lineContext.fillStyle = color("--chart-crosshair");
        lineContext.fillRect(x(activeBucket), top, 1, bottom - top);
      }
      const values = buckets.map((_, i) => rates(series.points[i] ?? zero));
      for (const [k, outcome] of outcomes.entries()) {
        const ctx = lineContext;
        ctx.lineWidth = 3 - 0.4 * k;
        ctx.lineJoin = "round";
        ctx.strokeStyle = ctx.fillStyle = color(outcome.color);
        ctx.setLineDash(outcome.dash);
        ctx.beginPath();
        let connected = false;
        for (const [i, row] of values.entries()) {
          if (row[k] === null) {
            connected = false;
            continue;
          }
          if (connected) ctx.lineTo(x(i), y(row[k]));
          else ctx.moveTo(x(i), y(row[k]));
          connected = true;
        }
        ctx.stroke();
        ctx.setLineDash([]);
        for (const [i, row] of values.entries()) {
          const isolated = values[i - 1]?.[k] == null && values[i + 1]?.[k] == null;
          if (row[k] === null || (!isolated && values.length > 12 && i !== activeBucket)) continue;
          ctx.beginPath();
          ctx.arc(x(i), y(row[k]), (i === activeBucket ? 5 : 3.8) - 0.8 * k, 0, fullCircle);
          ctx.fill();
        }
      }
    }

    function schedule() {
      if (frame || !series || group.closest("dialog:not([open])")) return;
      frame = requestAnimationFrame(() => {
        frame = 0;
        drawPie();
        drawTrend();
      });
    }

    function inspect(canvas, index, announce = false) {
      const isPie = canvas === pie;
      if (isPie ? activeSlice === index : activeBucket === index) return;
      if (isPie) activeSlice = index;
      else activeBucket = index;
      (isPie ? pieReadout : lineReadout).setAttribute("aria-live", announce ? "polite" : "off");
      updateReadouts();
      schedule();
    }

    function pointer(event) {
      const canvas = event.currentTarget;
      const rect = canvas.getBoundingClientRect();
      const px = event.clientX - rect.left;
      const py = event.clientY - rect.top;
      let selected = null;
      if (canvas === pie && ring) {
        const dx = px - ring.x;
        const dy = py - ring.y;
        const distance = Math.hypot(dx, dy);
        if (distance >= ring.inner && distance <= ring.radius + 3) {
          const angle = (Math.atan2(dy, dx) + Math.PI / 2 + fullCircle) % fullCircle;
          const position = angle / fullCircle * total(series.totals);
          let cumulative = 0;
          selected = series.totals.findIndex(count => (cumulative += count) > position);
          if (selected < 0) selected = null;
        }
      } else if (canvas === trend && plot && px >= plot.left && px <= plot.right && py >= plot.top && py <= plot.bottom) {
        selected = Math.round((px - plot.left) / (plot.right - plot.left) * (buckets.length - 1));
      }
      inspect(canvas, selected);
    }

    for (const canvas of [pie, trend]) {
      canvas.addEventListener("pointermove", pointer);
      canvas.addEventListener("pointerdown", pointer);
      canvas.addEventListener("pointerleave", event => {
        if (event.pointerType === "mouse" && document.activeElement !== canvas) inspect(canvas, null);
      });
      const selectable = () => canvas === pie
        ? outcomes.map((_, i) => i).filter(i => series.totals[i] > 0) : buckets.map((_, i) => i);
      canvas.addEventListener("focus", () => {
        if (canvas.matches(":focus-visible")) inspect(canvas, selectable()[0], true);
      });
      canvas.addEventListener("blur", () => inspect(canvas, null));
      canvas.addEventListener("keydown", event => {
        const choices = selectable();
        const current = choices.indexOf(canvas === pie ? activeSlice : activeBucket);
        let next;
        switch (event.key) {
          case "Home": next = 0; break;
          case "End": next = choices.length - 1; break;
          case "ArrowLeft": next = Math.max(0, current - 1); break;
          case "ArrowRight": next = Math.min(choices.length - 1, current + 1); break;
          default: return;
        }
        event.preventDefault();
        inspect(canvas, choices[next], true);
      });
    }
    if (typeof ResizeObserver !== "undefined") {
      const observer = new ResizeObserver(schedule);
      observer.observe(pie);
      observer.observe(trend);
    }
    window.addEventListener("resize", schedule);
    document.addEventListener("dashboardthemechange", schedule);
    document.fonts?.addEventListener("loadingdone", schedule);
    return setSeries;
  }

  chartPair(report.querySelector("[data-perf-charts]"), "overall")(overall);
  const dialog = document.getElementById("performance-dialog");
  if (!dialog) return;
  const showSeries = chartPair(dialog.querySelector("[data-perf-charts]"), "model");
  const title = dialog.querySelector("[data-dialog-model]");
  let opener;
  report.addEventListener("click", event => {
    const button = event.target.closest("[data-perf-model]");
    if (!button) return;
    const series = models[Number(button.dataset.perfModel)];
    if (!series) return;
    opener = button;
    title.textContent = button.textContent.trim();
    dialog.showModal();
    showSeries(series);
  });
  dialog.querySelector("[data-dialog-close]").addEventListener("click", () => dialog.close());
  dialog.addEventListener("close", () => opener?.focus({ preventScroll: true }));
  dialog.addEventListener("click", event => {
    if (event.target !== dialog) return;
    const rect = dialog.getBoundingClientRect();
    if (event.clientX < rect.left || event.clientX > rect.right || event.clientY < rect.top || event.clientY > rect.bottom) {
      dialog.close();
    }
  });
})();
