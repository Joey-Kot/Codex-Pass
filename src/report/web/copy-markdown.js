{
  const button = document.querySelector(".copy-markdown");
  if (button) {
    const { t } = DashboardI18n;
    const status = document.querySelector(".copy-status");
    const dialog = document.querySelector(".markdown-dialog");
    const field = dialog.querySelector("textarea");
    const expired = "These results expired. Reload the request logs and try again.";
    let dismissTimer;

    async function fetchMarkdown() {
      const response = await fetch(button.dataset.markdownUrl);
      if (response.status === 410) throw new Error(expired);
      if (!response.ok) throw new Error("Export failed");
      const blob = await response.blob();
      return blob.slice(0, blob.size, "text/plain");
    }

    async function writeClipboard(clipboard, markdown) {
      if (clipboard?.write && typeof ClipboardItem === "function") {
        // Start the write during the click, even if the query is still running.
        await clipboard.write([new ClipboardItem({ "text/plain": markdown })]);
      } else if (clipboard?.writeText) {
        const blob = await markdown;
        await clipboard.writeText(await blob.text());
      } else {
        return false;
      }
      return true;
    }

    function showSelection(text, tryLegacyCopy) {
      field.value = text;
      dialog.showModal();
      field.focus();
      field.select();
      if (tryLegacyCopy) {
        try {
          if (document.execCommand("copy")) {
            dialog.close();
            return true;
          }
        } catch {
          // The selected text remains available for manual copying.
        }
      }
      return false;
    }

    dialog.addEventListener("close", () => {
      field.value = "";
      button.focus({ preventScroll: true });
    });
    button.addEventListener("click", async () => {
      if (button.getAttribute("aria-busy") === "true") return;
      button.setAttribute("aria-busy", "true");
      clearTimeout(dismissTimer);
      status.textContent = t("Preparing Markdown…");
      try {
        const markdown = fetchMarkdown();
        const clipboard = navigator.clipboard;
        const [blob, copied] = await Promise.all([
          markdown, writeClipboard(clipboard, markdown).catch(() => false)
        ]);
        const allowLegacyCopy = !clipboard?.write && !clipboard?.writeText;
        const success = copied || showSelection(await blob.text(), allowLegacyCopy);
        status.textContent = success ? t("Markdown copied.") : "";
      } catch (error) {
        status.textContent = t(error?.message === expired ? expired : "Could not copy the request logs. Try again.");
      } finally {
        button.removeAttribute("aria-busy");
        dismissTimer = setTimeout(() => { status.textContent = ""; }, 5000);
      }
    });
    button.hidden = false;
  }
}
