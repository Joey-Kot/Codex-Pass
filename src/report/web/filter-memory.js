(() => {
  const prefix = "codex-pass.filters.";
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
  function filterQuery(params) {
    const query = new URLSearchParams();
    for (const name of ["time", "from", "to", "model", "endpoint", "outcome", "q"]) {
      if ((name === "from" || name === "to") && params.get("time") !== "custom") continue;
      for (const value of params.getAll(name)) {
        if (name === "time" || value !== "") query.append(name, value);
      }
    }
    return query.toString();
  }

  // Only a successful filter action replaces the saved choice. Opening a
  // drill-down or a shared URL can show a different result temporarily.
  const pending = read("pending");
  if (pending !== null) {
    write("pending", null);
    const query = filterQuery(new URLSearchParams(location.search));
    if (pending === path + "?" + query && form && !document.querySelector("main .error")) {
      write(path, query);
    }
  }

  if (form) {
    form.addEventListener("submit", () => {
      write("pending", path + "?" + filterQuery(new FormData(form)));
    });
    form.querySelector(".active-filter a")?.addEventListener("click", event => {
      const target = new URL(event.currentTarget.href);
      write("pending", target.pathname + "?" + filterQuery(target.searchParams));
    });
    form.querySelector(".reset").addEventListener("click", () => write(path, null));
  }

  function updateNavigation() {
    for (const link of document.querySelectorAll(".side-nav a, .topbar .brand")) {
      link.search = read(link.pathname) || "";
    }
  }
  updateNavigation();
  window.addEventListener("pageshow", updateNavigation);
})();
