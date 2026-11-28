(() => {
  const prefix = "codex-pass.filters.";
  const timeFields = ["time", "from", "to"];
  const pageFields = ["model", "endpoint", "outcome", "q"];
  const filterFields = [...timeFields, ...pageFields];
  const path = location.pathname;
  const form = document.querySelector("form.filters");

  function read(key) {
    try { return sessionStorage.getItem(prefix + key); } catch { return null; }
  }

  function write(key, value) {
    try {
      if (value === null) sessionStorage.removeItem(prefix + key);
      else sessionStorage.setItem(prefix + key, value);
    } catch { /* The dashboard also works without browser storage. */ }
  }

  // Keep repeated model names and the explicit empty time range (All time).
  // Pagination and time anchors belong to the current result set.
  function filterQuery(params, fields) {
    const query = new URLSearchParams();
    for (const name of fields) {
      if ((name === "from" || name === "to") && params.get("time") !== "custom") continue;
      for (const value of params.getAll(name)) {
        if (name === "time" || value !== "") query.append(name, value);
      }
    }
    return query;
  }

  function sameTab(event) {
    return !event.ctrlKey && !event.metaKey && !event.shiftKey && !event.altKey;
  }

  // Only a successful filter action replaces the saved choice. Opening a
  // drill-down or a shared URL can show a different result temporarily.
  const params = new URLSearchParams(location.search);
  const canRemember = form && !document.querySelector("main .error");
  const pending = read("pending");
  if (pending !== null) {
    write("pending", null);
    const destination = path + "?" + filterQuery(params, filterFields);
    if (canRemember && (pending === destination || pending === "page:" + destination)) {
      write(path, filterQuery(params, pageFields).toString());
      if (pending === destination) write("time", filterQuery(params, timeFields).toString());
    }
  }

  // Migrate an older per-page range when it matches the successfully applied
  // range on this page. The other pages may have saved different ranges.
  if (canRemember && read("time") === null) {
    const legacyTime = filterQuery(new URLSearchParams(read(path) ?? ""), timeFields).toString();
    if (legacyTime && legacyTime === filterQuery(params, timeFields).toString()) write("time", legacyTime);
  }

  if (form) {
    form.addEventListener("submit", () => {
      write("pending", path + "?" + filterQuery(new FormData(form), filterFields));
    });
    form.querySelector(".active-filter a")?.addEventListener("click", event => {
      if (!sameTab(event)) return;
      const target = new URL(event.currentTarget.href);
      write("pending", "page:" + target.pathname + "?" + filterQuery(target.searchParams, filterFields));
    });
    form.querySelector(".reset").addEventListener("click", event => {
      if (!sameTab(event)) return;
      write(path, null);
      write("time", "");
    });
  }

  function updateNavigation() {
    const time = filterQuery(new URLSearchParams(read("time") ?? ""), timeFields);
    for (const link of document.querySelectorAll(".site-nav a, .topbar .brand")) {
      const query = filterQuery(new URLSearchParams(read(link.pathname) ?? ""), pageFields);
      if (link.hasAttribute("data-time-filter")) {
        for (const [name, value] of time) query.set(name, value);
      }
      link.search = query.toString();
    }
  }
  updateNavigation();
  window.addEventListener("pageshow", updateNavigation);
})();
