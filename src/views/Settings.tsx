import { useEffect, useRef, useState } from "react";
import { api, type FullScreenMode } from "../api";
import { SourceIcon } from "../components/Glyph";
import { useHints } from "../components/Hints";
import { AddGame } from "../components/AddGame";
import { KeyFlow } from "../components/KeyFlow";
import { AccountFlow, steamCopy, xboxCopy } from "../components/AccountFlow";
import { HomeAppFlow } from "../components/HomeApp";
import { useScrollFocus } from "../hooks";
import { Layer, useInput } from "../input";
import { errorText, LANGUAGES, t } from "../i18n";
import { checkForUpdateNow, installUpdate, loadCatalog, openSetup, rescan, saveSettings, setHidden, toast, useStore } from "../store";
import { sound } from "../sound";
import type { AccountsStatus, Settings as S, Source } from "../types";

type Row =
  | { kind: "group"; label: string }
  | { kind: "toggle"; id: string; label: string; sub?: string; value: boolean; icon?: Source; set: (v: boolean) => void }
  | { kind: "button"; id: string; label: string; sub?: string; value?: string; icon?: Icon; soon?: boolean; run: () => void }
  | { kind: "slider"; id: string; label: string; sub?: string; value: number; min: number; max: number; step: number; icon?: Icon; set: (v: number) => void };

type Icon = Source | "ea" | "battlenet" | "art";
type Flow = "steam" | "xbox" | "sgdb" | "add" | "home" | null;
type Category = "library" | "accounts" | "interface" | "customisation" | "system";

const CATEGORIES: [Category, string, React.ReactNode][] = [
  ["library", "Library", <><rect x="3.5" y="3.5" width="7" height="7" rx="1.6" /><rect x="13.5" y="3.5" width="7" height="7" rx="1.6" /><rect x="3.5" y="13.5" width="7" height="7" rx="1.6" /><rect x="13.5" y="13.5" width="7" height="7" rx="1.6" /></>],
  ["accounts", "Accounts", <><circle cx="12" cy="8.5" r="3.8" /><path d="M4.5 20c1.2-3.6 4.1-5.5 7.5-5.5s6.3 1.9 7.5 5.5" /></>],
  ["interface", "Interface", <><rect x="3" y="4.5" width="18" height="12.5" rx="2.2" /><path d="M9 20.5h6M12 17v3.5" /></>],
  ["customisation", "Customisation", <><rect x="3" y="4.5" width="18" height="12.5" rx="2.2" /><path d="M9 20.5h6M12 17v3.5" /><circle cx="12" cy="17" r="3" /><path d="M9 17h6M12 14v6" /></>],
  ["system", "System", <><rect x="6" y="6" width="12" height="12" rx="2.2" /><path d="M9.5 2.8v3.2M14.5 2.8v3.2M9.5 18v3.2M14.5 18v3.2M2.8 9.5H6M2.8 14.5H6M18 9.5h3.2M18 14.5h3.2" /></>],
];

const MORE_STORES: [string, string, Icon][] = [
  ["epic", "Epic Games", "epic"],
  ["gog", "GOG", "gog"],
  ["ea", "EA app", "ea"],
  ["ubisoft", "Ubisoft Connect", "ubisoft"],
  ["battlenet", "Battle.net", "battlenet"],
];

function RowIcon({ icon }: { icon: Icon }) {
  if (icon === "art") {
    return (
      <svg className="source-icon" viewBox="0 0 24 24" fill="none" stroke="currentColor" strokeWidth="1.8" strokeLinejoin="round">
        <rect x="3.5" y="3.5" width="17" height="17" rx="3" />
        <circle cx="9" cy="9" r="1.8" />
        <path d="m20 15-4.5-4.5L6 20" />
      </svg>
    );
  }
  if (icon === "ea" || icon === "battlenet") {
    return <span className="source-icon source-text">{icon === "ea" ? "EA" : "B"}</span>;
  }
  return <SourceIcon source={icon} />;
}

const SOURCES: [Exclude<Source, "custom">, string][] = [
  ["steam", "Steam"],
  ["epic", "Epic Games"],
  ["gog", "GOG Galaxy"],
  ["xbox", "Xbox / Game Pass"],
  ["ubisoft", "Ubisoft Connect"],
];

/** Where the player was: a new language remounts the interface, and they should stay put. */
const place = { category: "library" as Category, zone: "categories" as "categories" | "rows", index: 0 };

export function Settings({ active }: { active: boolean }) {
  const settings = useStore((s) => s.settings);
  const games = useStore((s) => s.games);
  const scanning = useStore((s) => s.scanning);
  const version = useStore((s) => s.version);
  const update = useStore((s) => s.update);
  const checkingUpdate = useStore((s) => s.checkingUpdate);
  const [category, setCategory] = useState<Category>(place.category);
  const [zone, setZone] = useState<"categories" | "rows">(place.zone);
  const [index, setIndex] = useState(place.index);
  useEffect(() => void Object.assign(place, { category, zone, index }), [category, zone, index]);
  const [autostart, setAutostart] = useState(false);
  const [flow, setFlow] = useState<Flow>(null);
  const [accounts, setAccounts] = useState<AccountsStatus | null>(null);
  const [mode, setMode] = useState<FullScreenMode | null>(null);
  const list = useRef<HTMLDivElement>(null);

  useEffect(() => {
    api.getAutostart().then(setAutostart).catch(() => {});
    api.accountsStatus().then(setAccounts).catch(() => {});
  }, []);

  const signInAsk = useStore((s) => s.signInAsk);
  useEffect(() => {
    if (!signInAsk) return;
    setCategory("accounts");
    setFlow(signInAsk);
    useStore.setState({ signInAsk: null });
  }, [signInAsk]);

  // Again on every visit: the home app is picked in Windows' own Settings.
  useEffect(() => {
    if (active) api.fullScreenMode().then(setMode).catch(() => {});
  }, [active]);

  useEffect(() => {
    list.current?.scrollTo({ top: 0 });
  }, [category]);
  // Scrolls only when the focused row nears an edge: the lists are short, rows stay put.
  useScrollFocus(list, `${category}${zone}${index}`);

  if (!settings) return null;
  const steam = accounts?.steam;
  const patch = (p: Partial<S>) => saveSettings(p);
  const hidden = games.filter((g) => g.hidden);

  const library: Row[] = [
    {
      kind: "button",
      id: "rescan",
      label: scanning ? t("Scanning…") : t("Refresh library"),
      sub: t("Look for new installs across all launchers"),
      run: () => rescan(),
    },
    {
      kind: "button",
      id: "add",
      label: t("Add a game manually"),
      sub: t("Any .exe, shortcut or .url: games outside a store, emulators, Battle.net, EA app"),
      run: () => setFlow("add"),
    },
    { kind: "group", label: t("Stores on this PC") },
    ...SOURCES.map(
      ([id, label]): Row => ({
        kind: "toggle",
        id: `src-${id}`,
        label,
        sub: t("Show games installed with {store}", { store: label }),
        icon: id,
        value: settings.sources[id],
        set: (v) => {
          patch({ sources: { ...settings.sources, [id]: v } }).then(() => rescan(true));
        },
      }),
    ),
    ...(hidden.length
      ? [
          { kind: "group", label: t("Hidden games · {n}", { n: hidden.length }) } as Row,
          ...hidden.map(
            (g): Row => ({ kind: "button", id: `hidden-${g.id}`, label: g.name, value: t("Unhide"), run: () => setHidden(g, false) }),
          ),
        ]
      : []),
  ];

  const accountRows: Row[] = [
    {
      kind: "button",
      id: "acc-steam",
      icon: "steam",
      label: "Steam",
      sub: steam?.connected
        ? steam.user
          ? steam.owned === 1
            ? t("1 game on {user}, playtime from every device", { user: steam.user })
            : t("{n} games on {user}, playtime from every device", { n: steam.owned, user: steam.user })
          : steam.owned === 1
            ? t("1 game on your account, playtime from every device")
            : t("{n} games on your account, playtime from every device", { n: steam.owned })
        : t("Sign in to see every game you own and playtime from all your devices"),
      value: steam?.connected ? t("Connected") : t("Sign in"),
      run: () => setFlow("steam"),
    },
    {
      kind: "button",
      id: "acc-xbox",
      icon: "xbox",
      label: "Xbox",
      sub: accounts?.xboxGamertag
        ? t("Signed in as {gamertag}: play history and minutes played", { gamertag: accounts.xboxGamertag })
        : t("Play history and minutes played across your Xbox PC games"),
      value: accounts?.xboxGamertag ? t("Connected") : t("Sign in"),
      run: () => setFlow("xbox"),
    },
    { kind: "group", label: t("Artwork") },
    {
      kind: "button",
      id: "sgdb",
      icon: "art",
      label: "SteamGridDB",
      sub: t("Art for games Steam doesn't know, and more covers, backgrounds and logos to pick from on any game's page"),
      value: settings.steamgriddbKey ? t("Connected") : t("Connect"),
      run: () => setFlow("sgdb"),
    },
    { kind: "group", label: t("More stores") },
    ...MORE_STORES.map(
      ([id, label, icon]): Row => ({ kind: "button", id: `acc-${id}`, icon, label, value: t("Coming soon"), soon: true, run: () => toast(t("{store} accounts are coming later", { store: label })) }),
    ),
  ];

  const languageAt = Math.max(0, LANGUAGES.findIndex((l) => l.id === settings.language));
  const interfaceRows: Row[] = [
    {
      kind: "button",
      id: "language",
      label: t("Language"),
      sub: t("System follows the language of Windows"),
      value: t(LANGUAGES[languageAt].label),
      // Cycles, like a console's option row.
      run: () => patch({ language: LANGUAGES[(languageAt + 1) % LANGUAGES.length].id }),
    },
    {
      kind: "toggle",
      id: "trailers",
      label: t("Trailers"),
      sub: t("Play a muted trailer behind the game you stop on"),
      value: settings.trailers,
      set: (v) => patch({ trailers: v }),
    },
    {
      kind: "toggle",
      id: "gamepass",
      label: t("Game Pass catalog"),
      sub: t("Browse the PC Game Pass catalog and install from it"),
      value: settings.gamePass,
      set: (v) => patch({ gamePass: v }).then(loadCatalog),
    },
    {
      kind: "toggle",
      id: "sounds",
      label: t("Interface sounds"),
      value: settings.sounds,
      set: (v) => patch({ sounds: v }),
    },
  ];

  const customisation: Row[] = [
    { kind: "group", label: t("Library cards") },
    {
      kind: "slider",
      id: "lib-card-size",
      label: t("Card size"),
      sub: t("Adjust the size of game cards in the library"),
      value: settings.libraryCardSize ?? 1.0,
      min: 0.5,
      max: 2.0,
      step: 0.05,
      set: (v) => patch({ libraryCardSize: v }),
    },
    {
      kind: "slider",
      id: "lib-card-radius",
      label: t("Card corners"),
      sub: t("Adjust the roundness of card corners in the library"),
      value: settings.libraryCardRadius ?? 0.95,
      min: 0.2,
      max: 2.0,
      step: 0.05,
      set: (v) => patch({ libraryCardRadius: v }),
    },
    { kind: "group", label: t("Home shelf cards") },
    {
      kind: "slider",
      id: "home-card-size",
      label: t("Card size"),
      sub: t("Adjust the size of game cards on the home shelf"),
      value: settings.homeCardSize ?? 1.0,
      min: 0.5,
      max: 2.0,
      step: 0.05,
      set: (v) => patch({ homeCardSize: v }),
    },
    {
      kind: "slider",
      id: "home-card-radius",
      label: t("Card corners"),
      sub: t("Adjust the roundness of card corners on the home shelf"),
      value: settings.homeCardRadius ?? 0.95,
      min: 0.2,
      max: 2.0,
      step: 0.05,
      set: (v) => patch({ homeCardRadius: v }),
    },
    { kind: "group", label: t("Navigation") },
    {
      kind: "toggle",
      id: "hide-apps",
      label: t("Hide Apps tab"),
      sub: t("Hide the Apps tab from the top navigation"),
      value: settings.hiddenTabs?.includes("apps") ?? false,
      set: (v) => {
        const tabs = settings.hiddenTabs ?? [];
        const next = v ? [...tabs, "apps"] : tabs.filter((t) => t !== "apps");
        patch({ hiddenTabs: next });
      },
    },
    {
      kind: "toggle",
      id: "hide-library",
      label: t("Hide Library tab"),
      sub: t("Hide the Library tab from the top navigation"),
      value: settings.hiddenTabs?.includes("library") ?? false,
      set: (v) => {
        const tabs = settings.hiddenTabs ?? [];
        const next = v ? [...tabs, "library"] : tabs.filter((t) => t !== "library");
        patch({ hiddenTabs: next });
      },
    },
    {
      kind: "toggle",
      id: "hide-xbox",
      label: t("Hide Xbox tab"),
      sub: t("Hide the Xbox tab from the top navigation"),
      value: settings.hiddenTabs?.includes("gamepass") ?? false,
      set: (v) => {
        const tabs = settings.hiddenTabs ?? [];
        const next = v ? [...tabs, "gamepass"] : tabs.filter((t) => t !== "gamepass");
        patch({ hiddenTabs: next });
      },
    },
    {
      kind: "toggle",
      id: "hide-steam",
      label: t("Hide Steam tab"),
      sub: t("Hide the Steam tab from the top navigation"),
      value: settings.hiddenTabs?.includes("steam") ?? false,
      set: (v) => {
        const tabs = settings.hiddenTabs ?? [];
        const next = v ? [...tabs, "steam"] : tabs.filter((t) => t !== "steam");
        patch({ hiddenTabs: next });
      },
    },
    {
      kind: "toggle",
      id: "hide-home",
      label: t("Hide Home tab"),
      sub: t("Hide the Home tab from the top navigation"),
      value: settings.hiddenTabs?.includes("home") ?? false,
      set: (v) => {
        const tabs = settings.hiddenTabs ?? [];
        const next = v ? [...tabs, "home"] : tabs.filter((t) => t !== "home");
        patch({ hiddenTabs: next });
      },
    },
  ];

  const system: Row[] = [
    ...(update
      ? ([
          {
            kind: "button",
            id: "update",
            label: t("Update to Mantel {version}", { version: update }),
            sub: t("Installs in under a minute and restarts Mantel"),
            value: t("Install"),
            run: () => void installUpdate(),
          },
        ] as Row[])
      : ([
          {
            kind: "button",
            id: "check-update",
            label: t("Check for updates"),
            sub: `Mantel ${version}`,
            value: checkingUpdate ? t("Checking…") : t("Check"),
            run: () => void checkForUpdateNow(),
          },
        ] as Row[])),
    {
      kind: "toggle",
      id: "autostart",
      label: t("Start with Windows"),
      sub: t("Boot straight into Mantel, like a console"),
      value: autostart,
      set: (v) => {
        setAutostart(v);
        api.setAutostart(v).catch((e) => toast(errorText(e), "warn"));
      },
    },
    {
      kind: "toggle",
      id: "minimize",
      label: t("Minimize while playing"),
      sub: t("Mantel steps aside during a game and comes back when it closes"),
      value: settings.minimizeOnLaunch,
      set: (v) => patch({ minimizeOnLaunch: v }),
    },
    {
      kind: "button",
      id: "setup",
      label: t("Run setup again"),
      sub: t("Language, accounts and how the handheld starts, step by step"),
      run: openSetup,
    },
    ...(mode?.supported
      ? ([
          { kind: "group", label: t("Xbox mode") },
          {
            kind: "button",
            id: "home-app",
            label: t("Home app"),
            sub: mode.home
              ? t("Xbox mode starts in Mantel, and Home in Game Bar comes back to it")
              : t("Start Xbox mode in Mantel, and come back to it with Home in Game Bar"),
            value: mode.home ? "Mantel" : t("Set up"),
            // Once it's Mantel, Windows' own page is where to pick another app.
            run: () => (mode.home ? void api.powerAction("home-app-settings").catch((e) => toast(errorText(e), "warn")) : setFlow("home")),
          },
        ] as Row[])
      : []),
  ];

  const rows = { library, accounts: accountRows, interface: interfaceRows, customisation, system }[category];
  const focusable = rows.map((r, n) => (r.kind === "group" ? -1 : n)).filter((n) => n >= 0);
  const i = focusable.includes(index) ? index : focusable[0];
  const pos = focusable.indexOf(i);
  const catPos = CATEGORIES.findIndex(([id]) => id === category);

  const pick = (c: Category) => {
    setCategory(c);
    setIndex(0);
  };
  const activate = (row: Row) => {
    if (row.kind === "toggle") {
      row.set(!row.value);
      sound.toggle();
    } else if (row.kind === "button") {
      sound.select();
      row.run();
    }
    // Slider activation is handled by left/right in SettingsInput
  };

  const currentRow = rows[i];

  return (
    <SettingsInput
      active={active && !flow}
      zone={zone}
      currentRow={currentRow}
      onMove={(d) => {
        if (zone === "categories") {
          const next = CATEGORIES[catPos + d];
          if (!next) return "edge";
          pick(next[0]);
          return;
        }
        const next = focusable[pos + d];
        if (next === undefined) return "edge";
        setIndex(next);
      }}
      onEnter={() => setZone("rows")}
      onLeave={() => setZone("categories")}
      onActivate={() => activate(rows[i])}
      onSliderChange={(d) => {
        if (currentRow?.kind === "slider") {
          const nextValue = Math.max(currentRow.min, Math.min(currentRow.max, currentRow.value + d * currentRow.step));
          currentRow.set(Math.round(nextValue * 100) / 100);
          sound.move();
        }
      }}
    >
      <main className={`settings zone-${zone}`}>
        <h1 className="page-title">{t("Settings")}</h1>
        <div className="settings-body">
          <nav className="settings-cats">
            {CATEGORIES.map(([id, label, icon]) => (
              <button
                key={id}
                className={`settings-cat ${id === category ? "is-current" : ""} ${id === category && zone === "categories" ? "is-focused" : ""}`}
                onClick={() => {
                  pick(id);
                  setZone("categories");
                }}
              >
                <svg viewBox="0 0 24 24" fill="none" stroke="currentColor" strokeWidth="1.8" strokeLinecap="round" strokeLinejoin="round">
                  {icon}
                </svg>
                {t(label)}
                {id === "system" && update && <span className="settings-badge" />}
              </button>
            ))}
          </nav>
          <div className="settings-list" ref={list}>
            {rows.map((row, n) =>
              row.kind === "group" ? (
                <div className="settings-group" key={`g${n}`}>{row.label}</div>
              ) : (
                <div
                  key={row.id}
                  className={`setting ${zone === "rows" && n === i ? "is-focused" : ""} ${row.kind === "button" && row.soon ? "is-soon" : ""}`}
                  onClick={() => {
                    setZone("rows");
                    setIndex(n);
                    activate(row);
                  }}
                >
                  {row.kind === "toggle" && row.icon && <SourceIcon source={row.icon} />}
                  {row.kind === "button" && row.icon && <RowIcon icon={row.icon} />}
                  <div className="setting-text">
                    <div className="setting-label">{row.label}</div>
                    {row.sub && <div className="setting-sub">{row.sub}</div>}
                  </div>
                  {row.kind === "toggle" ? (
                    <span className={`switch ${row.value ? "on" : ""}`}><span /></span>
                  ) : row.kind === "slider" ? (
                    <div className="setting-slider">
                      <input
                        type="range"
                        min={row.min}
                        max={row.max}
                        step={row.step}
                        value={row.value}
                        onChange={(e) => row.set(Number(e.target.value))}
                        onKeyDown={(e) => e.stopPropagation()}
                      />
                      <span className="setting-value">{row.value.toFixed(2)}</span>
                    </div>
                  ) : (
                    row.value && <span className="setting-value">{row.value}</span>
                  )}
                </div>
              ),
            )}
            {category === "system" && <div className="settings-foot">Mantel {version} · playmantel.com</div>}
          </div>
        </div>
        {flow === "add" && <AddGame onClose={() => setFlow(null)} />}
        {(flow === "steam" || flow === "xbox") && <AccountFlow copy={(flow === "steam" ? steamCopy : xboxCopy)(accounts)} onChange={setAccounts} onClose={() => setFlow(null)} />}
        {flow === "home" && (
          <HomeAppFlow
            onClose={() => {
              setFlow(null);
              api.fullScreenMode().then(setMode).catch(() => {});
            }}
          />
        )}
        {flow === "sgdb" && (
          <KeyFlow
            service="SteamGridDB"
            title={t("Better artwork")}
            intro={t("A free community library of covers, backgrounds and logos. Mantel uses it for games Steam doesn't have.")}
            howTo={[t("Open SteamGridDB and log in with Steam"), t("Preferences → API → Generate API key"), t("Copy it, come back here and paste it")]}
            url="https://www.steamgriddb.com/profile/preferences/api"
            site="steamgriddb.com"
            connected={!!settings.steamgriddbKey}
            status={settings.steamgriddbKey ? t("Connected · key ••••{last4}", { last4: settings.steamgriddbKey.slice(-4) }) : undefined}
            onSubmit={async (key) => {
              if (!/^[0-9a-f]{32}$/i.test(key)) throw t("That doesn't look like a SteamGridDB key (32 letters and digits).");
              await patch({ steamgriddbKey: key });
              rescan(true);
            }}
            onDisconnect={async () => {
              await patch({ steamgriddbKey: "" });
            }}
            onClose={() => setFlow(null)}
          />
        )}
      </main>
    </SettingsInput>
  );
}

/** Separate component so hooks run unconditionally regardless of the early return above. */
function SettingsInput({
  active,
  zone,
  currentRow,
  onMove,
  onEnter,
  onLeave,
  onActivate,
  onSliderChange,
  children,
}: {
  active: boolean;
  zone: "categories" | "rows";
  currentRow: Row | undefined;
  onMove: (d: number) => "edge" | void;
  onEnter: () => void;
  onLeave: () => void;
  onActivate: () => void;
  onSliderChange: (d: number) => void;
  children: React.ReactNode;
}) {
  useInput(
    (a) => {
      if (a === "up") return onMove(-1);
      if (a === "down") return onMove(1);
      if (zone === "categories") {
        if (a === "a" || a === "right") return onEnter();
        if (a === "left") return "edge";
        return false;
      }
      if (a === "a") {
        onActivate();
        return "silent";
      }
      if (currentRow?.kind === "slider") {
        if (a === "left") return onSliderChange(-1);
        if (a === "right") return onSliderChange(1);
      }
      if (a === "left" || a === "b") return onLeave();
      if (a === "right") return "edge";
      return false;
    },
    Layer.view,
    active,
  );
  useHints(
    zone === "categories"
      ? [["a", "Open"], ["dpad", "Move"], ["menu", "Control center"]]
      : currentRow?.kind === "slider"
        ? [["dpad", "Decrease"], ["dpad", "Increase"], ["b", "Back"], ["menu", "Control center"]]
        : [["a", "Select"], ["b", "Back"], ["menu", "Control center"]],
    Layer.view,
    active,
  );
  return <>{children}</>;
}
