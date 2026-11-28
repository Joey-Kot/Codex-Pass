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
  const axisDate = chartAxisDate(locale, axis);
  const labels = buckets.map(bucket => formatProxyTime(bucket.start, axisDate));
  const compactLabels = compactChartAxis(locale, axis, buckets.map(bucket => bucket.start));
  const outcomes = [
    { key: "success", label: t("Succeeded"), rate: t("Success rate"), color: "--chart-success", ink: "--positive", dash: [] },
    { key: "failure", label: t("Failed"), rate: t("Failure rate"), color: "--chart-failure", ink: "--negative", dash: [6, 3] },
    { key: "canceled", label: t("Canceled"), rate: t("Cancellation rate"), color: "--chart-canceled", ink: "--warning", dash: [2, 3] },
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
  function rateLabel(value) { return value === null ? t("No data") : percent.format(value); }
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
    const pieTooltip = chartTooltip(slices);
    const lineTooltip = chartTooltip(lines);
    let series = null;
    let activeSlice = null;
    let activeBucket = null;
    let ring = null;
    let plot = null;
    let frame = 0;
    let pieAnchor = null;
    let lineY = null;

    function legendItem(list, outcome, label, interactive = false) {
      const item = document.createElement("li");
      item.className = "perf-legend-item";
      item.dataset.outcome = outcome.key;
      const row = interactive ? document.createElement("button") : item;
      if (interactive) {
        row.type = "button";
        row.className = "perf-legend-button";
        item.append(row);
      }
      const swatch = document.createElement("span");
      swatch.className = "perf-swatch";
      swatch.setAttribute("aria-hidden", "true");
      const name = document.createElement("span");
      name.className = "perf-legend-label";
      name.textContent = label;
      row.append(swatch, name);
      list.append(item);
      return { item, row };
    }
    const pieItems = outcomes.map((outcome, i) => {
      const { item, row } = legendItem(pieLegend, outcome, outcome.label, true);
      const count = document.createElement("strong");
      count.className = "perf-legend-count";
      const value = document.createElement("span");
      value.className = "perf-legend-value";
      row.append(count, value);
      legendItem(trendLegend, outcome, outcome.rate);
      const select = (announce = false) => {
        pieAnchor = null;
        if (series?.totals[i] > 0) inspect(pie, i, announce);
      };
      row.addEventListener("pointerenter", (event) => {
        if (event.pointerType === "mouse") select();
      });
      row.addEventListener("pointerleave", (event) => {
        if (event.pointerType === "mouse") inspect(pie, null);
      });
      row.addEventListener("focus", () => {
        if (row.matches(":focus-visible")) select(true);
      });
      row.addEventListener("click", () => select(true));
      return { item, row, count, value };
    });

    function describe(canvas, readout, kind) {
      readout.id = scope + "-" + kind + "-readout";
      canvas.setAttribute("aria-describedby", [canvas.getAttribute("aria-describedby"), readout.id].filter(Boolean).join(" "));
    }
    describe(pie, pieReadout, "pie");
    describe(trend, lineReadout, "trend");

    function updateReadouts() {
      pieReadout.textContent = requests(total(series.totals));
      const selection = document.createElement("span");
      selection.className = "chart-selection";
      selection.textContent = t("Selected range");
      lineReadout.replaceChildren(selection);
      const values = rates(series.totals);
      for (const [i, outcome] of outcomes.entries()) {
        const stat = chartStat(outcome.rate, rateLabel(values[i]), outcome.color);
        stat.style.setProperty("--stat-ink", "var(" + outcome.ink + ")");
        lineReadout.append(stat);
      }
    }

    function setSeries(next) {
      series = next;
      const completed = total(series.totals);
      activeSlice = activeBucket = ring = plot = null;
      pieTooltip.hide();
      lineTooltip.hide();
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
        for (const [i, parts] of pieItems.entries()) {
          const count = series.totals[i];
          parts.item.removeAttribute("aria-current");
          parts.row.disabled = count === 0;
          parts.count.textContent = integer.format(count);
          parts.value.textContent = percent.format(count / completed);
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
      const inner = radius * 0.70;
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
        pieContext.globalAlpha = activeSlice === null || activeSlice === i ? 1 : .48;
        pieContext.fill();
        start = end;
      }
      pieContext.globalAlpha = 1;
      drawRingLabels(pieContext, ring, integer.format(completed), t("Requests"), style);
      movePieTooltip();
    }

    function drawTrend() {
      const box = prepare(trend, lineContext);
      if (!box || !buckets.length) return;
      const { width, height, style, color } = box;
      const compactAxis = mobileDashboard.matches;
      lineContext.font = `${compactAxis ? 10 : 11}px ${style.fontFamily}`;
      const left = Math.ceil(lineContext.measureText(tickPercent.format(1)).width) + 9;
      const right = width - 8;
      const top = 10;
      const bottom = height - (compactAxis && axis === "dateTime" ? 30 : 19);
      if (left >= right || top >= bottom) return;
      const x = i => buckets.length === 1 ? (left + right) / 2 : left + i / (buckets.length - 1) * (right - left);
      plot = { left, right, top, bottom, x };
      const y = rate => bottom - rate * (bottom - top);
      lineContext.textAlign = "right";
      lineContext.textBaseline = "middle";
      for (const rate of [0, .25, .5, .75, 1]) {
        lineContext.fillStyle = color("--chart-axis-text");
        lineContext.fillText(tickPercent.format(rate), left - 6, y(rate));
        lineContext.fillStyle = color(rate === 0 ? "--chart-baseline" : "--chart-grid");
        lineContext.fillRect(left, y(rate), right - left, 1);
      }
      lineContext.fillStyle = color("--chart-axis-text");
      if (compactAxis) drawCompactChartAxis(lineContext, compactLabels, x, { width, left, right, bottom });
      else {
        lineContext.textBaseline = "top";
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
      }
      if (activeBucket !== null) {
        lineContext.strokeStyle = color("--chart-crosshair");
        lineContext.lineWidth = 1;
        lineContext.setLineDash([3, 4]);
        lineContext.beginPath();
        lineContext.moveTo(x(activeBucket), top);
        lineContext.lineTo(x(activeBucket), bottom);
        lineContext.stroke();
        lineContext.setLineDash([]);
      }
      const values = buckets.map((_, i) => rates(series.points[i] ?? zero));
      for (const [k, outcome] of outcomes.entries()) {
        const ctx = lineContext;
        ctx.lineWidth = 2 - 0.25 * k;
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
          if (row[k] === null || (!isolated && i !== activeBucket)) continue;
          ctx.beginPath();
          ctx.arc(x(i), y(row[k]), (i === activeBucket ? 5 : 3.8) - 0.8 * k, 0, fullCircle);
          ctx.fill();
          if (i === activeBucket) {
            ctx.strokeStyle = color("--chart-marker-stroke");
            ctx.lineWidth = 1;
            ctx.stroke();
          }
        }
      }
      moveLineTooltip();
    }

    function movePieTooltip() {
      if (activeSlice === null || !ring) return;
      pieTooltip.move(pie, pieAnchor?.x ?? ring.x + ring.radius * .65, pieAnchor?.y ?? ring.y - ring.radius * .55);
    }

    function moveLineTooltip() {
      if (activeBucket === null || !plot) return;
      lineTooltip.move(trend, plot.x(activeBucket), lineY ?? (plot.top + plot.bottom) / 2);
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
      if ((isPie ? activeSlice === index : activeBucket === index) && !announce) {
        if (isPie) movePieTooltip(); else moveLineTooltip();
        return;
      }
      if (isPie) {
        if (activeSlice !== null) pieItems[activeSlice].item.removeAttribute("aria-current");
        activeSlice = index;
        if (index === null) pieTooltip.hide();
        else {
          const count = series.totals[index];
          const { label, color } = outcomes[index];
          pieItems[index].item.setAttribute("aria-current", "true");
          pieTooltip.show(label, [[t("Requests"), integer.format(count)], [t("Share"), percent.format(count / total(series.totals))]], color, announce);
          movePieTooltip();
        }
      } else {
        activeBucket = index;
        if (index === null) lineTooltip.hide();
        else {
          const { start, end } = buckets[index];
          const values = rates(series.points[index] ?? zero);
          lineTooltip.show(chartRangeLabel(start, end, locale, axis),
            outcomes.map(({ rate, color }, i) => [rate, rateLabel(values[i]), color]), null, announce);
          moveLineTooltip();
        }
      }
      schedule();
    }

    function pointer(event, dragging = false) {
      const canvas = event.currentTarget;
      const rect = canvas.getBoundingClientRect();
      const px = event.clientX - rect.left;
      const py = event.clientY - rect.top;
      let selected = null;
      if (canvas === pie && ring) {
        pieAnchor = { x: px, y: py };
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
      } else if (canvas === trend && plot && (dragging || (px >= plot.left && px <= plot.right && py >= plot.top && py <= plot.bottom))) {
        lineY = Math.max(plot.top, Math.min(plot.bottom, py));
        const fraction = Math.max(0, Math.min(1, (px - plot.left) / (plot.right - plot.left)));
        selected = Math.round(fraction * (buckets.length - 1));
      }
      inspect(canvas, selected);
    }

    for (const canvas of [pie, trend]) {
      bindChartPointer(canvas, pointer, () => inspect(canvas, null), canvas === trend);
      const selectable = () => canvas === pie
        ? outcomes.map((_, i) => i).filter(i => series.totals[i] > 0) : buckets.map((_, i) => i);
      canvas.addEventListener("focus", () => {
        if (canvas.matches(":focus-visible")) inspect(canvas, selectable()[0], true);
      });
      canvas.addEventListener("keydown", event => {
        if (event.key === "Escape" && (canvas === pie ? activeSlice !== null : activeBucket !== null)) {
          event.preventDefault();
          inspect(canvas, null);
          return;
        }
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
        pieAnchor = lineY = null;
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
