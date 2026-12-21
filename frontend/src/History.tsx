import { useEffect, useState } from "react";
import { api, Build, Deployment, Environment } from "./api";
import Icon, { IconName } from "./icons";
import LogActions from "./LogActions";

interface Props {
  env: Environment;
  builds: Build[];
  deployments: Deployment[];
  onConnect: () => void;
  onRebuild: () => void;
  onError: (err: unknown) => void;
}

interface Entry {
  kind: "build" | "deploy";
  id: string;
  status: string;
  trigger: string;
  sha: string | null;
  message: string | null;
  author: string | null;
  /** Headline for work that has no commit: creating the database, installing modules... */
  system: string;
  summary: string;
  log: string;
  at: string;
}

const busyState = (s: string) => s === "running" || s === "queued";

function ago(at: string) {
  const s = Math.max(0, (Date.now() - Date.parse(at)) / 1000);
  if (s < 60) return "hace un momento";
  if (s < 3600) return `hace ${Math.floor(s / 60)} min`;
  if (s < 86400) return `hace ${Math.floor(s / 3600)} h`;
  return new Date(at).toLocaleDateString();
}

const hue = (name: string) => [...name].reduce((n, c) => (n * 31 + c.charCodeAt(0)) % 360, 7);

const RESULT: Record<string, string> = { success: "Correcto", failed: "Falló", queued: "En cola", running: "En curso" };

const SYSTEM: Record<string, [string, IconName]> = {
  database: ["Base de datos", "backups"],
  backup: ["Respaldo", "backups"],
  restore: ["Restauración de un respaldo", "history"],
  editor: ["Cambios desde el editor", "editor"],
  upgrade: ["Prueba de upgrade", "upgrade"],
  commit: ["Commit y push desde el editor", "branch"],
  modules: ["Instalación de módulos", "box"],
  provision: ["Creación del entorno", "plus"],
  refresh: ["Copia desde producción", "backups"],
  idle_stop: ["Apagado por inactividad", "history"],
};

function systemTitle(d: Deployment) {
  if (SYSTEM[d.trigger]) return SYSTEM[d.trigger][0];
  return "Despliegue";
}

// Rebuilding would not repeat these.
const NO_REBUILD = ["database", "backup", "restore", "editor", "upgrade", "commit", "idle_stop"];

/** The one line that says why it failed, so the log rarely has to be opened. */
function reason(e: Entry) {
  if (e.summary) return e.summary;
  if (e.status !== "failed") return "";
  const lines = e.log.split("\n").map((l) => l.trim());
  const found =
    lines.find((l) => l.startsWith("ERROR: ")) ??
    lines.find((l) => /^(MODULOS_NO_CARGAN|CONFLICT|DB_)/.test(l)) ??
    [...lines].reverse().find((l) => / (ERROR|CRITICAL) |Error: /.test(l));
  const text = found?.replace(/^ERROR: /, "") ?? "Abre el log para ver el detalle.";
  return text.length > 420 ? `${text.slice(0, 420)}...` : text;
}

type Tab = "all" | "build" | "deploy" | "backup";
const TAB_LABEL: Record<Tab, string> = { all: "Todo", build: "Builds", deploy: "Despliegues", backup: "Respaldos" };
const PAGE = 25;

interface Page {
  builds: Build[];
  deployments: Deployment[];
  more: boolean;
}

function toEntries(builds: Build[], deployments: Deployment[], hideNoise: boolean): Entry[] {
  return [
    ...builds.map<Entry>((b) => ({
      kind: "build",
      id: b.id,
      status: b.status,
      trigger: b.trigger,
      sha: b.commit_sha,
      message: b.commit_message,
      author: b.commit_author,
      system: "Build",
      summary: b.summary,
      log: [b.excerpt, b.log].filter(Boolean).join("\n\n---- log completo ----\n"),
      at: b.created_at,
    })),
    // The deploy that follows a good build is already told by the build's own entry.
    ...deployments
      // Backups have their own tab; only their failures belong here.
      .filter((d) => !hideNoise || (d.trigger !== "build" && d.trigger !== "backup") || d.status === "failed")
      .map<Entry>((d) => ({
        kind: "deploy",
        id: d.id,
        status: d.status,
        trigger: d.trigger,
        sha: d.commit_sha,
        message: d.commit_message,
        author: d.commit_author,
        system: systemTitle(d),
        summary: "",
        log: d.log,
        at: d.created_at,
      })),
  ].sort((a, b) => b.at.localeCompare(a.at));
}

export default function History({ env, builds, deployments, onConnect, onRebuild, onError }: Props) {
  const [open, setOpen] = useState<string | null>(null);
  const [tab, setTab] = useState<Tab>("all");
  const [text, setText] = useState("");
  const [search, setSearch] = useState("");
  // The newest page is asked again whenever the environment's own refresh sees something change;
  // "Cargar más" adds older pages after it. Both come from the same server-side ordering.
  const [found, setFound] = useState<Page | undefined>(undefined);
  const [older, setOlder] = useState<{ builds: Build[]; deployments: Deployment[]; more: boolean | null }>({
    builds: [],
    deployments: [],
    more: null,
  });
  const [loading, setLoading] = useState(false);
  const live = env.status === "running";
  const filtered = tab !== "all" || search !== "";

  // Typing waits a moment before it searches.
  useEffect(() => {
    const t = setTimeout(() => setSearch(text.trim()), 400);
    return () => clearTimeout(t);
  }, [text]);

  useEffect(() => {
    setOlder({ builds: [], deployments: [], more: null });
    setFound(undefined);
  }, [env.id, tab, search]);

  // What changed in the live data: the page is asked again only when there is something new.
  const signature = [...builds, ...deployments].map((x) => x.id + x.status).join();
  useEffect(() => {
    let alive = true;
    api
      .history(env.id, { tab, q: search, limit: PAGE })
      .then((p) => alive && setFound(p))
      .catch(onError);
    return () => {
      alive = false;
    };
  }, [env.id, tab, search, signature, onError]);

  // Until the first answer arrives, the live data fills the screen.
  const first = found ?? (filtered ? undefined : { builds, deployments, more: true });
  const entries = toEntries(
    [...(first?.builds ?? []), ...older.builds],
    [...(first?.deployments ?? []), ...older.deployments],
    !filtered && !found,
  ).filter((e, i, all) => all.findIndex((o) => o.kind === e.kind && o.id === e.id) === i);
  const hasMore = !!found && (older.more ?? found.more);

  const loadMore = async () => {
    const oldest = entries[entries.length - 1]?.at;
    setLoading(true);
    try {
      const p = await api.history(env.id, { tab, q: search, before: oldest, limit: PAGE });
      setOlder((o) => ({
        builds: [...o.builds, ...p.builds],
        deployments: [...o.deployments, ...p.deployments],
        more: p.more,
      }));
    } catch (err) {
      onError(err);
    } finally {
      setLoading(false);
    }
  };

  const latestGood = entries.find((e) => e.status === "success")?.id;
  const rebuildable = entries.find((e) => !NO_REBUILD.includes(e.trigger))?.id;

  const controls = (
    <div className="history-controls">
      <nav className="tabs small">
        {(Object.keys(TAB_LABEL) as Tab[]).map((t) => (
          <button key={t} className={tab === t ? "active" : ""} onClick={() => setTab(t)}>
            {TAB_LABEL[t]}
          </button>
        ))}
      </nav>
      <input
        className="filter"
        placeholder="Buscar por commit, autor o sha..."
        value={text}
        onChange={(e) => setText(e.target.value)}
      />
    </div>
  );

  if (entries.length === 0)
    return (
      <>
        {controls}
        <div className="card empty">
          {filtered && !found ? "Buscando..." : filtered ? "Nada coincide con lo que buscas." : "Sin actividad todavía."}
        </div>
      </>
    );

  return (
    <div className="history">
      {controls}
      {entries.map((e) => {
        const expanded = open === e.id;
        const why = reason(e);
        return (
          <div key={e.kind + e.id} className="hentry">
            {e.author ? (
              <span className="avatar" style={{ background: `hsl(${hue(e.author)} 45% 45%)` }}>
                {e.author.slice(0, 1).toUpperCase()}
              </span>
            ) : (
              <span className={`avatar system ${e.status}`}>
                <Icon name={SYSTEM[e.trigger]?.[1] ?? "box"} />
              </span>
            )}
            <article className={`hcard ${e.status}`}>
              <div className="hcard-head">
                <div className="hcard-title">
                  <b>{e.message ?? e.system}</b>
                  <span className="meta">
                    {e.author && <span>{e.author}</span>}
                    {e.sha && <code>{e.sha.slice(0, 7)}</code>}
                    <span title={new Date(e.at).toLocaleString()}>{ago(e.at)}</span>
                    <span>{e.trigger}</span>
                  </span>
                </div>
                <span className={`pill ${e.status}`}>
                  {e.status === "running" && <span className="spinner" />}
                  {e.kind === "build" ? "Build" : "Deploy"} · {RESULT[e.status] ?? e.status}
                </span>
              </div>
              {why && <div className={`callout ${e.status === "failed" ? "bad" : ""}`}>{why}</div>}
              <div className="hcard-foot">
                <button className="link" onClick={() => setOpen(expanded ? null : e.id)}>
                  {expanded ? "Ocultar log" : "Ver log"}
                </button>
                <span className="spacer" />
                {live && e.id === rebuildable && !busyState(e.status) && (
                  <button className="secondary small" onClick={onRebuild}>
                    Rebuild
                  </button>
                )}
                {live && e.id === latestGood && (
                  <button className="connect small" onClick={onConnect}>
                    Connect
                  </button>
                )}
              </div>
              {expanded && (
                <>
                  <LogActions
                    name={`${env.name}-${e.sha?.slice(0, 7) ?? e.id.slice(0, 8)}`}
                    load={() => api.report(env.id, e.id)}
                    onError={onError}
                  />
                  <pre className={`logs ${e.status === "failed" ? "error-log" : ""}`}>
                    {e.log || (busyState(e.status) ? "en curso..." : "(sin salida)")}
                  </pre>
                </>
              )}
            </article>
          </div>
        );
      })}
      {hasMore && (
        <button className="secondary load-more" disabled={loading} onClick={loadMore}>
          {loading ? "Cargando..." : "Cargar más"}
        </button>
      )}
    </div>
  );
}
