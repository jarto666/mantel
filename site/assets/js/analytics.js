// playmantel.com: Google Analytics, only for visitors who accept it. Nothing is loaded from
// Google before that. Vercel Web Analytics, which sets no cookies, counts everyone.
(() => {
  // The web stream's Measurement ID. While empty there is no banner and no Google.
  const ID = "G-2JGK1ECFVR";
  if (!ID) return;
  const KEY = "mantel-analytics";

  const choice = () => {
    try {
      return localStorage.getItem(KEY);
    } catch {
      return null;
    }
  };

  function start() {
    window[`ga-disable-${ID}`] = false;
    if (window.gtag) return;
    window.dataLayer = window.dataLayer || [];
    window.gtag = function () {
      window.dataLayer.push(arguments);
    };
    // Counting only: nothing for advertising.
    gtag("consent", "default", { analytics_storage: "granted", ad_storage: "denied", ad_user_data: "denied", ad_personalization: "denied" });
    gtag("js", new Date());
    gtag("config", ID, { allow_google_signals: false, allow_ad_personalization_signals: false });
    const script = document.createElement("script");
    script.async = true;
    script.src = `https://www.googletagmanager.com/gtag/js?id=${ID}`;
    document.head.append(script);
  }

  function stop() {
    window[`ga-disable-${ID}`] = true;
    const domain = location.hostname.replace(/^www\./, "");
    for (const cookie of document.cookie.split("; ")) {
      const name = cookie.split("=")[0];
      if (name !== "_ga" && !name.startsWith("_ga_")) continue;
      for (const where of ["", `; domain=${domain}`, `; domain=.${domain}`]) {
        document.cookie = `${name}=; max-age=0; path=/${where}`;
      }
    }
  }

  // ---------- The question: both answers weigh the same ----------

  let banner = null;
  function ask() {
    if (banner) return;
    banner = document.createElement("section");
    banner.className = "consent";
    banner.setAttribute("aria-label", "Analytics cookies");
    // The link sits in the buttons' row, so left and right on a controller go answer to answer.
    banner.innerHTML = `<p>May Google Analytics count your visit? It uses cookies.</p>
      <div>
        <button type="button" class="btn btn-sm" data-answer="yes">Accept</button>
        <button type="button" class="btn btn-sm" data-answer="no">Decline</button>
        <a href="/privacy#this-website">Privacy</a>
      </div>`;
    banner.addEventListener("click", (e) => {
      const answer = e.target.closest("[data-answer]")?.dataset.answer;
      if (!answer) return;
      try {
        localStorage.setItem(KEY, answer);
      } catch {}
      banner.remove();
      banner = null;
      if (answer === "yes") start();
      else stop();
    });
    document.body.append(banner);
  }

  // The way back to the question, at the bottom of the page.
  const links = document.querySelector(".footer-links");
  if (links) {
    const again = document.createElement("button");
    again.type = "button";
    again.textContent = "Cookie settings";
    again.addEventListener("click", ask);
    links.append(again);
  }

  if (choice() === "yes") start();
  else if (choice() !== "no") ask();
})();
