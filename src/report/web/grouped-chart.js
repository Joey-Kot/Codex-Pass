(() => {
  const card = document.getElementById("grouped-chart");
  if (!card) return;
  const { t } = DashboardI18n;
  const { axis, interval, buckets, series } = JSON.parse(card.dataset.series);
  const points = buckets.map(([start, end]) => ({ start, end }));
  const populated = new Set();
  for (const { points: counts } of series) {
    for (const index of Object.keys(counts)) populated.add(Number(index));
  }

  const { view } = card.closest("main").dataset;
  const statuses = {
    success: ["Succeeded", "--chart-success"],
    failure: ["Failed", "--chart-failure"],
    canceled: ["Canceled", "--chart-canceled"],
    in_progress: ["Unfinished", "--chart-pie-other"],
  };
  const legend = card.querySelector(".chart-toggles");
  const paletteSize = 8;
  const lines = series.map(({ name, points: counts }, index) => {
    const status = view === "outcomes" && Object.hasOwn(statuses, name) ? statuses[name] : null;
    const color = status?.[1] ?? "--chart-pie-" + (index % paletteSize + 1);
    let label = status ? t(status[0]) : name || t("Unknown");
    if (view === "models" && name === "(unknown)") label = t("(unknown)");
    const toggle = document.createElement("label");
    toggle.className = "line-toggle";
    toggle.style.setProperty("--series", "var(" + color + ")");
    const box = document.createElement("input");
    box.type = "checkbox";
    box.checked = index < paletteSize;
    const caption = document.createElement("span");
    caption.textContent = label;
    toggle.append(box, caption);
    legend.append(toggle);
    const dash = index < paletteSize ? [] : [6, 3];
    return { color, label, counts, box, dash };
  });
  legend.hidden = lines.length === 0;

  const setSeries = mountLineChart(card, { axis, interval, points, scrollTooltip: true });
  function refresh() {
    const visible = lines.filter(({ box }) => box.checked).map(({ color, label, counts, dash }) => ({
      color,
      label,
      dash,
      // A missing category in a populated interval has a measured count of zero.
      values: points.map((_, index) => populated.has(index) ? BigInt(counts[index] ?? 0) : null),
    }));
    let message = "";
    if (!lines.length) message = "No requests match this time range.";
    else if (!visible.length) message = "Select a request line to view the chart.";
    setSeries(visible, message);
  }
  legend.addEventListener("change", refresh);
  refresh();
})();
