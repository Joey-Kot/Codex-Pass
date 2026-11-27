// This small, synchronous head script applies the saved theme before the stylesheet paints.
const DashboardPreferences = (() => {
  const languages = ["en", "zh-CN", "fr", "de", "it", "ja"];
  const languageKey = "codex-pass.language";
  const themeKey = "codex-pass.theme";
  function read(key) {
    if (history.state?.[key] != null) return history.state[key];
    try {
      return localStorage.getItem(key);
    } catch {
      return null;
    }
  }
  function save(key, value) {
    const state = { ...history.state };
    try {
      localStorage.setItem(key, value);
      if (!Object.hasOwn(state, key)) return;
      delete state[key];
    } catch {
      // Allow a language switch to survive the page reload when browser storage is blocked.
      state[key] = value;
    }
    try { history.replaceState(state, ""); } catch {}
  }
  function language() {
    const value = read(languageKey);
    return languages.includes(value) ? value : "en";
  }
  function theme() {
    return read(themeKey) === "dark" ? "dark" : "light";
  }

  const root = document.documentElement;
  root.lang = language();
  root.dataset.theme = theme();
  return { languages, language, theme, languageKey, themeKey, save };
})();
