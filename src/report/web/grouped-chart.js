(() => {
  const requestCharts = document.getElementById("grouped-request-charts");
  if (!requestCharts) return;
  const { t } = DashboardI18n;
  const { axis, interval, buckets, series } = JSON.parse(requestCharts.dataset.series);
  const points = buckets.map(([start, end]) => ({ start, end }));
  const noRequests = "No requests match this time range.";
  const populated = new Set();
  for (const { points: counts } of series) {
    for (const index of Object.keys(counts)) populated.add(Number(index));
  }

  const main = requestCharts.closest("main");
  const { view } = main.dataset;
  // Keep the same extra colors when a chart shows a subset of models.
  for (let index = chartPaletteSize; index < series.length; index++) {
    const hue = (19 + (index - chartPaletteSize) * 137.508) % 360;
    main.style.setProperty(chartSeriesColor(index), `hsl(${hue} 64% var(--chart-extra-lightness))`);
  }
  const otherLabels = {
    endpoints: { otherLabel: "Other endpoints", otherDetailsLabel: "View {n} other endpoints" },
    models: { otherLabel: "Other models", otherDetailsLabel: "View {n} other models" },
  }[view];
  const statuses = {
    success: { label: "Succeeded", color: "--chart-success", ink: "--positive" },
    failure: { label: "Failed", color: "--chart-failure", ink: "--negative" },
    canceled: { label: "Canceled", color: "--chart-canceled", ink: "--warning" },
    in_progress: { label: "Unfinished", color: "--chart-pie-other", ink: "--muted" },
  };
  function categoryLabel(name) {
    if (view === "models" && name === "(unknown)") return t("(unknown)");
    return name || t("Unknown");
  }

  const requests = series.map(({ name, requests: total, points: counts }, index) => {
    const status = view === "outcomes" && Object.hasOwn(statuses, name) ? statuses[name] : {};
    return {
      name,
      color: status.color ?? chartSeriesColor(index),
      label: status.label ? t(status.label) : categoryLabel(name),
      ink: status.ink,
      count: BigInt(total),
      counts,
    };
  });
  mountSharePie(document.getElementById("grouped-request-share"), requests, {
    metric: "Requests",
    units: ["{n} request", "{n} requests"],
    emptyMessage: noRequests,
    compactCounts: false,
    ...otherLabels,
  });
  // A missing category in a populated interval has a measured request count of zero.
  mountGroupLines(document.getElementById("grouped-chart"), requests, {
    measurements: ({ count, counts }) => ({
      summary: count,
      values: points.map((_, index) => populated.has(index) ? BigInt(counts[index] ?? 0) : null),
    }),
    emptyMessage: noRequests,
    selectMessage: "Select a request line to view the chart.",
  });

  const tokenCharts = document.getElementById("grouped-token-charts");
  if (!tokenCharts) return;
  const colorsByName = new Map(requests.map(({ name, color }) => [name, color]));
  const tokens = JSON.parse(tokenCharts.dataset.series).map(({ name, total, points: counts }) => ({
    name,
    label: categoryLabel(name),
    color: colorsByName.get(name),
    count: BigInt(total),
    counts,
  }));
  const noUsage = series.length ? "No reported usage" : noRequests;
  mountSharePie(document.getElementById("grouped-token-share"), tokens.filter(({ count }) => count > 0n), {
    metric: "Tokens",
    units: ["{n} token", "{n} tokens"],
    emptyMessage: tokens.length ? "No tokens consumed in this time range." : noUsage,
    ...otherLabels,
  });
  mountGroupLines(document.getElementById("grouped-token-trend"), tokens, {
    measurements: ({ count, counts }) => ({
      summary: count,
      values: points.map((_, index) => counts[index] === undefined ? null : BigInt(counts[index])),
    }),
    emptyMessage: noUsage,
    selectMessage: "Select a token line to view the chart.",
  });

  const cacheChart = document.getElementById("model-cache-chart");
  if (!cacheChart) return;
  const cacheByModel = new Map(JSON.parse(cacheChart.dataset.series).map(({ name, points }) => [name, points]));
  const cacheLines = requests.flatMap(({ name, color, label }) => {
    const counts = cacheByModel.get(name);
    return counts ? [{ color, label, counts }] : [];
  });
  mountGroupLines(cacheChart.querySelector(".grouped-chart"), cacheLines, {
    measurements: ({ counts }) => cacheRateSeries(points.map((_, index) => counts[index])),
    emptyMessage: series.length ? "No requests reported both cache and positive input counts." : noRequests,
    selectMessage: "Select a cache hit rate line to view the chart.",
    rateChart: true,
  });

  function mountGroupLines(panel, lines, { measurements, emptyMessage, selectMessage, rateChart = false }) {
    const legend = panel.querySelector(".chart-toggles");
    const toggles = lines.map(({ color, label }, index) => chartLineToggle(legend, label, color, index < chartPaletteSize));
    legend.hidden = lines.length === 0;

    const setSeries = mountLineChart(panel, { axis, interval, points, rateChart, showSwatches: true, scrollTooltip: true });
    function refresh() {
      const visible = lines.flatMap((line, index) => {
        if (!toggles[index].checked) return [];
        const { color, label, ink } = line;
        return [{ color, label, ink, ...measurements(line) }];
      });
      let message = "";
      if (!lines.length) message = emptyMessage;
      else if (!visible.length) message = selectMessage;
      setSeries(visible, message);
    }
    legend.addEventListener("change", refresh);
    refresh();
  }
})();
