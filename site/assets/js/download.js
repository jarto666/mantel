// playmantel.com: one press of Download starts the installer and opens a window that shows
// the way past SmartScreen. Without JavaScript the links lead to GitHub's release page.
(() => {
  // ---------- The installer itself, not GitHub's release page ----------

  // The release page lists the updater's files next to the installer, so ask GitHub for the
  // installer's own link. If GitHub doesn't answer, the release page is the way.
  let installer = null;
  function latestInstaller() {
    installer ??= fetch("https://api.github.com/repos/jarto666/mantel/releases/latest")
      .then((r) => (r.ok ? r.json() : Promise.reject(r.status)))
      .then((release) => {
        const asset = release.assets.find((a) => a.name.endsWith("_x64-setup.exe"));
        if (!asset) throw new Error("no installer");
        return { url: asset.browser_download_url, version: release.tag_name.replace(/^v/, "") };
      })
      .catch(() => (installer = null));
    return installer;
  }

  // ---------- The window ----------

  const box = document.createElement("dialog");
  box.className = "get";
  box.setAttribute("aria-labelledby", "get-title");
  box.innerHTML = `<div>
    <h2 class="display" id="get-title">Downloading Mantel</h2>
    <p class="lead" role="status"></p>
    <h3>Windows protected your PC?</h3>
    <ol>
      <li><span>Open the file you downloaded.</span></li>
      <li><span>When Windows warns you, choose <b>More info</b>.</span></li>
      <li><span>Choose <b>Run anyway</b>.</span></li>
    </ol>
    <p class="fineprint">That's Microsoft Defender SmartScreen: it warns about installers that aren't code-signed, and Mantel's isn't yet. If your browser holds the file back, choose to keep it.</p>
    <div class="actions">
      <button type="button" class="btn btn-primary" data-close><span class="glyph face b" aria-hidden="true">B</span>Close</button>
      <button type="button" class="btn" data-again>Download again</button>
    </div>
  </div>`;
  document.body.append(box);
  const status = box.querySelector("[role=status]");

  let busy = false;
  let releases = "";
  async function download() {
    if (busy) return;
    busy = true;
    status.textContent = "Asking GitHub for the newest installer…";
    const found = await Promise.race([latestInstaller(), new Promise((r) => setTimeout(r, 3000, null))]);
    busy = false;
    if (!found) {
      box.close(); // so that Back from the release page finds the site as it was
      return void location.assign(releases);
    }
    status.textContent = `Mantel ${found.version} should be downloading now.`;
    location.assign(found.url);
  }

  // A click outside closes too: one that starts and ends on the backdrop, so a drag that
  // slips out of the window leaves it open.
  const outside = (e) => {
    const r = box.getBoundingClientRect();
    return e.target === box && (e.clientX < r.left || e.clientX > r.right || e.clientY < r.top || e.clientY > r.bottom);
  };
  let startedOutside = false;
  box.addEventListener("pointerdown", (e) => (startedOutside = outside(e)));
  box.addEventListener("click", (e) => {
    if ((startedOutside && outside(e)) || e.target.closest("[data-close]")) box.close();
    else if (e.target.closest("[data-again]")) download();
    startedOutside = false;
  });

  document.addEventListener("click", (e) => {
    const link = e.target.closest?.('a[href$="/releases/latest"]');
    if (!link || e.button || e.metaKey || e.ctrlKey || e.shiftKey || e.altKey) return;
    e.preventDefault();
    window.gtag?.("event", "download_click"); // only there once analytics are accepted
    releases = link.href;
    if (!box.open) box.showModal();
    box.scrollTop = 0; // on a very small screen, focusing Close would open it at the bottom
    download();
  });
})();
