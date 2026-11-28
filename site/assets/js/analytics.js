// playmantel.com: Google Analytics, for counting only. Vercel Web Analytics, which sets no
// cookies, counts visits too.
(() => {
  // The web stream's Measurement ID. While empty there is no Google.
  const ID = "G-2JGK1ECFVR";
  if (!ID) return;
  // A browser that pressed Decline while the site still asked stays uncounted.
  try {
    if (localStorage.getItem("mantel-analytics") === "no") return;
  } catch {}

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
})();
