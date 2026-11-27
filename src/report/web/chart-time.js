function chartAxisDate(locale, axis) {
  const clock = { hour: "2-digit", minute: "2-digit", hourCycle: "h23" };
  const day = { month: "short", day: "numeric" };
  const axisFields = {
    seconds: { ...clock, second: "2-digit" }, time: clock, dateTime: { ...day, ...clock },
    date: day, fullDate: { ...day, year: "numeric" }, month: { year: "numeric", month: "short" }, year: { year: "numeric" },
  };
  return new Intl.DateTimeFormat(locale, { ...axisFields[axis], timeZone: "UTC" });
}

// Keep the proxy's wall clock and its offset, including across DST transitions.
function formatProxyTime(timestamp, formatter, showOffset = false) {
  const parts = /^(.*T[\d:]+)([+-]\d{2}:\d{2})$/.exec(timestamp);
  if (!parts) return timestamp;
  const wallClock = new Date(parts[1] + "Z");
  if (!Number.isFinite(wallClock.getTime())) return timestamp;
  return formatter.format(wallClock) + (showOffset ? " " + parts[2] : "");
}
