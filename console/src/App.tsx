import { useCallback, useEffect, useRef, useState } from "react";

import { getStatus, type Status, getToken, setToken, UNAUTHORIZED_EVENT } from "./api";
import { KIND_PAGES } from "./kinds";
import { Budgets } from "./pages/Budgets";
import { CallerKeys } from "./pages/CallerKeys";
import { Playground } from "./pages/Playground";
import { Overview } from "./pages/Overview";
import { ProviderKeys } from "./pages/ProviderKeys";
import { Resources } from "./pages/Resources";
import { SignIn } from "./pages/SignIn";

interface NavItem {
  id: string;
  label: string;
}

const NAV: NavItem[] = [
  { id: "overview", label: "Overview" },
  { id: "playground", label: "Playground" },
  { id: "models", label: "Models" },
  { id: "provider-keys", label: "Provider keys" },
  { id: "caller-keys", label: "Caller keys" },
  { id: "routing", label: "Routing" },
  { id: "limits", label: "Limits" },
  { id: "budgets", label: "Budgets" },
  { id: "guardrails", label: "Guardrails" },
  { id: "plugins", label: "Guardrail plugins" },
  { id: "cache", label: "Cache" },
  { id: "mcp", label: "MCP servers" },
  { id: "a2a", label: "A2A agents" },
];

const icons: Record<string, string> = {
  overview: "M3 3h7v7H3zM14 3h7v7h-7zM3 14h7v7H3zM14 14h7v7h-7z",
  playground: "M4 3h16v15H9l-5 4zM10 7v7l5-3.5z",
  models: "M12 2 3 7v10l9 5 9-5V7zM3 7l9 5 9-5M12 12v10",
  "provider-keys": "M9 11a5 5 0 1 1 4 4l-6 6H3v-4zM16 8h.1",
  "caller-keys": "M3 20v-1a6 6 0 0 1 12 0v1M13 7a4 4 0 1 1-8 0 4 4 0 0 1 8 0M16 12l2 2 4-5",
  routing: "M12 21v-7q0-8-9-8m9 8q0-8 9-8M6 3 3 6l3 3m12-6 3 3-3 3",
  budgets: "M20 8H5a2 2 0 0 1 0-4h13v4M3 6v12a2 2 0 0 0 2 2h15V8M20 12h-5v4h5",
  limits: "M3 18a10 10 0 1 1 18 0H3zM12 14l5-6",
  guardrails: "M12 2 4 5v7q0 6 8 10 8-4 8-10V5zM8 12l3 3 5-6",
  plugins: "M8 3v5m8-5v5M5 8h14v3a7 7 0 0 1-14 0zM12 18v4",
  cache: "M4 6a8 3 0 1 0 16 0 8 3 0 1 0-16 0v12a8 3 0 0 0 16 0V6M4 12a8 3 0 0 0 16 0",
  mcp: "M3 4h18v6H3zM3 14h18v6H3zM7 7h1m-1 10h1",
  a2a: "M3 7h18l-4-4M21 17H3l4 4",
};

function pageFromHash(): string {
  const id = window.location.hash.replace(/^#\/?/, "");
  return NAV.some((item) => item.id === id) ? id : "overview";
}

function storedTheme(): "light" | "dark" {
  return localStorage.getItem("kalgateway.theme") === "dark" ? "dark" : "light";
}

export function App() {
  const [token, setTokenState] = useState<string | null>(() => getToken());
  const [page, setPage] = useState<string>(() => pageFromHash());
  const [theme, setTheme] = useState<"light" | "dark">(storedTheme);
  const [empty, setEmpty] = useState(false);
  const [identity, setIdentity] = useState<Status["identity"] | null>(null);
  useEffect(() => {
    let current = true;
    setIdentity(null);
    if (token)
      void getStatus()
        .then((status) => {
          if (current) {
            setIdentity(status.identity);
            setEmpty(status.runtime.models === 0 && !localStorage.getItem("kalgateway.setupSkipped"));
          }
        })
        .catch(() => {
          /* The status view reports connectivity errors. */
        });
    return () => {
      current = false;
    };
  }, [token]);
  const navRef = useRef<HTMLElement>(null);

  useEffect(() => {
    document.documentElement.dataset.theme = theme;
    localStorage.setItem("kalgateway.theme", theme);
  }, [theme]);

  useEffect(() => {
    const onHash = () => setPage(pageFromHash());
    window.addEventListener("hashchange", onHash);
    return () => window.removeEventListener("hashchange", onHash);
  }, []);

  // On a narrow screen the sections are one scrolling row, so the current
  // one may start off-screen. Bring it into view when the page changes.
  useEffect(() => {
    const nav = navRef.current;
    if (nav === null || nav.scrollWidth <= nav.clientWidth) {
      return;
    }
    nav
      .querySelector<HTMLElement>('[aria-current="page"]')
      ?.scrollIntoView({ block: "nearest", inline: "center" });
  }, [page]);

  const signOut = useCallback(() => {
    setToken(null);
    setTokenState(null);
  }, []);

  useEffect(() => {
    window.addEventListener(UNAUTHORIZED_EVENT, signOut);
    return () => window.removeEventListener(UNAUTHORIZED_EVENT, signOut);
  }, [signOut]);

  const signedIn = useCallback((value: string) => {
    setToken(value);
    setTokenState(value);
  }, []);

  if (token === null) {
    return <SignIn onSignedIn={signedIn} />;
  }

  const kindPage = KIND_PAGES[page];
  const readOnly =
    identity === null ||
    identity?.role === "viewer" ||
    (identity?.role === "operator" && !["limits", "budgets"].includes(page));

  return (
    <div className="shell">
      <aside className="sidebar">
        <div className="brand">
          <img src="/console/mark.svg" alt="" />
          <span>KalGateway</span>
        </div>
        <nav className="nav" aria-label="Sections" ref={navRef}>
          {NAV.map((item) => (
            <a
              key={item.id}
              href={"#/" + item.id}
              aria-current={page === item.id ? "page" : undefined}
            >
              <svg
                viewBox="0 0 24 24"
                width="17"
                height="17"
                aria-hidden="true"
                fill="none"
                stroke="currentColor"
                strokeWidth="1.7"
                strokeLinecap="round"
                strokeLinejoin="round"
              >
                <path d={icons[item.id]} />
              </svg>
              {item.label}
            </a>
          ))}
        </nav>
        <div className="sidebar-foot">
          <button
            className="button"
            aria-label={theme === "dark" ? "Use light theme" : "Use dark theme"}
            onClick={() => setTheme(theme === "dark" ? "light" : "dark")}
          >
            <span className="theme-label">Use {theme === "dark" ? "light" : "dark"} theme</span>
            <svg
              width="18"
              height="18"
              viewBox="0 0 24 24"
              aria-hidden="true"
              fill="none"
              stroke="currentColor"
              strokeWidth="1.8"
            >
              <circle cx="12" cy="12" r="9" />
              <path fill="currentColor" d="M12 3a9 9 0 0 0 0 18Z" />
            </svg>
          </button>
          <button className="button" onClick={signOut}>
            Sign out
          </button>
        </div>
      </aside>
      <main className="main">
        {identity && (
          <div className="access-line">
            <strong>{identity.name}</strong> · {identity.role}
            {page !== "overview" && readOnly && " · Read only"}
          </div>
        )}
        {page === "overview" && empty && identity?.role === "admin" && (
          <div className="card card-head">
            <a href="#/playground" onClick={() => setEmpty(false)}>Connect your first model in Playground →</a>
            <button className="button" onClick={() => {
              localStorage.setItem("kalgateway.setupSkipped", "1");
              setEmpty(false);
            }}>Skip setup</button>
          </div>
        )}
        {page === "overview" && <Overview />}
        {page !== "overview" && (
          <fieldset className="access-panel" disabled={readOnly}>
            {page === "playground" && !readOnly && <Playground />}
            {page === "playground" && readOnly && <p>Only administrators can open the playground and set up models.</p>}
            {page === "provider-keys" && <ProviderKeys />}
            {page === "budgets" && <Budgets />}
            {page === "caller-keys" && <CallerKeys />}
            {kindPage !== undefined && <Resources key={kindPage.kind} page={kindPage} />}
          </fieldset>
        )}
      </main>
    </div>
  );
}
