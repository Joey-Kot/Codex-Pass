(() => {
  const root = document.getElementById("usage-chart");
  if (!root) return;
  const { interval, axis, points, models } = JSON.parse(root.dataset.series);
  const { locale, t } = DashboardI18n;
  mountUsagePie(root.querySelector('[data-chart="distribution"]'), models, compactChartCount(locale));

  const metrics = {
    requests: { label: t("Requests"), color: "--chart-total" },
    total: { label: t("Total"), color: "--chart-total" },
    input: { label: t("Input"), color: "--chart-input" },
    cache: { label: t("Cache"), color: "--chart-cache" },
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
    const line = { key, ...metrics[key], fill: key === "requests", lineWidth: key === "total" ? 2.4 : 2 };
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
      return { ...line, values, hasMeasurements: inputs > 0n, summary: cacheRate(hits, inputs) };
    }
    let sum = null;
    const values = points.map((point) => {
      const value = key === "requests" ? (point.requests || null) : point.tokens[key];
      if (value === null) return null;
      const count = BigInt(value);
      sum = (sum ?? 0n) + count;
      return count;
    });
    return { ...line, values, hasMeasurements: sum !== null, summary: sum };
  }

  for (const card of root.querySelectorAll("[data-line-chart]")) {
    const type = card.dataset.lineChart;
    const tokenChart = type === "tokens";
    const rateChart = type === "cache-rate";
    const keys = tokenChart ? tokenKeys : [rateChart ? "rate" : "requests"];
    const series = keys.map(seriesFor);
    const checkboxes = Array.from(card.querySelectorAll('input[type="checkbox"]'));
    const setSeries = mountLineChart(card, { axis, interval, points, rateChart, compactTooltip: tokenChart, showSwatches: tokenChart });
    if (tokenChart) {
      // Input and output may be reported in different intervals. Combine the
      // components once over the whole range, just as the backend does per bin.
      const input = series.find(({ key }) => key === "input").summary;
      const output = series.find(({ key }) => key === "output").summary;
      series.find(({ key }) => key === "total").summary =
        input === null || output === null ? null : input + output;
      try {
        const saved = JSON.parse(sessionStorage.getItem(preference));
        if (Array.isArray(saved)) {
          for (const box of checkboxes) box.checked = saved.includes(box.value);
        }
      } catch {
        // Users can still toggle the legend when browser storage is unavailable.
      }
    }

    function refresh() {
      const checked = checkboxes.filter((box) => box.checked).map((box) => box.value);
      const visible = series.filter(({ key }) => !tokenChart || checked.includes(key));
      let message = "";
      if (!points.length) message = "No requests match these filters.";
      else if (!visible.length) message = "Select a token line to view the chart.";
      else if (visible.every(({ hasMeasurements }) => !hasMeasurements)) {
        if (rateChart) message = "No requests reported both cache and positive input counts.";
        else if (visible.length === 1 && visible[0].key === "total") {
          message = "No interval reported both input and output tokens.";
        } else message = "No values reported for the selected token lines.";
      }
      const label = tokenChart && !message ? t("Token usage over time: {lines}", {
        lines: new Intl.ListFormat(locale, { type: "unit" }).format(visible.map(({ label }) => label)),
      }) : "";
      setSeries(visible, message, label);
    }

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
    refresh();
  }
})();
