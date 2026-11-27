const DashboardI18n = (() => {
  const locale = document.documentElement.lang;
  const index = DashboardPreferences.languages.indexOf(locale) - 1;

  function t(source, params = {}) {
    const message = index >= 0 && Object.hasOwn(dashboardMessages, source)
      ? dashboardMessages[source][index] : source;
    return message.replace(/\{(\w+)\}/g, (placeholder, key) =>
      Object.hasOwn(params, key) ? params[key] : placeholder);
  }

  // Only translate explicitly marked UI copy. Other text may be a model, endpoint or log value.
  function translate(container) {
    if (locale === "en") return;
    for (const element of container.querySelectorAll("[data-i18n], [data-i18n-attrs]")) {
      if (element.hasAttribute("data-i18n")) {
        const node = Array.from(element.childNodes).find(child =>
          child.nodeType === Node.TEXT_NODE && child.data.trim());
        if (node) {
          const text = node.data.trim();
          const source = element.dataset.i18n || text;
          node.data = node.data.replace(text, () => t(source, element.dataset));
        }
      }
      for (const attribute of (element.dataset.i18nAttrs || "").split(/\s+/).filter(Boolean)) {
        const source = element.getAttribute("data-i18n-" + attribute) || element.getAttribute(attribute);
        if (source) element.setAttribute(attribute, t(source, element.dataset));
      }
    }
  }

  return { locale, t, translate };
})();

DashboardI18n.translate(document);
const pageHeading = document.querySelector("main h1");
if (pageHeading) document.title = pageHeading.textContent + " · Codex-Pass";
