import { useCallback, useEffect, useState } from "react";
import { api, Build, Deployment, Environment, Repo, Stage } from "./api";
import { openConnect } from "./connect";
import LogActions from "./LogActions";

interface Props {
  projectId: string;
  envs: Environment[];
  onError: (err: unknown) => void;
}

interface Card {
  id: string;
  envId: string;
  repoId: string | null;
  status: string;
  trigger: string;
  sha: string | null;
  message: string | null;
  author: string | null;
  summary: string;
  detail: string;
  at: string;
  finished: string | null;
}

const ORDER: Record<Stage, number> = { production: 0, staging: 1, development: 2 };
const busyState = (s: string) => s === "running" || s === "queued";

function duration(c: Card) {
  if (!c.finished) return busyState(c.status) ? "en curso" : "";
  const s = Math.max(0, Math.round((Date.parse(c.finished) - Date.parse(c.at)) / 1000));
  return `${Math.floor(s / 60)}:${String(s % 60).padStart(2, "0")}`;
}

const fromBuild = (b: Build): Card => ({
  id: b.id,
  envId: b.instance_id ?? "",
  repoId: b.repo_id,
  status: b.status,
  trigger: b.trigger,
  sha: b.commit_sha,
  message: b.commit_message,
  author: b.commit_author,
  summary: b.summary,
  detail: [b.excerpt, b.log].filter(Boolean).join("\n\n---- log completo ----\n"),
  at: b.created_at,
  finished: b.finished_at,
});

const fromDeploy = (envId: string, d: Deployment): Card => ({
  id: d.id,
  envId,
  repoId: d.repo_id,
  status: d.status,
  trigger: d.trigger,
  sha: d.commit_sha,
  message: d.commit_message,
  author: d.commit_author,
  summary: "",
  detail: d.log,
  at: d.created_at,
  finished: d.finished_at,
});

/** One row per branch, one card per change, newest first. */
export default function BuildsBoard({ projectId, envs, onError }: Props) {
  const [cards, setCards] = useState<Card[] | undefined>(undefined);
  const [repos, setRepos] = useState<Repo[]>([]);
  const [filter, setFilter] = useState("");
  const [open, setOpen] = useState<string | null>(null);
  const ids = envs.map((e) => e.id).join(",");

  const load = useCallback(async () => {
    try {
      const envIds = ids ? ids.split(",") : [];
      const [builds, linked, deploys] = await Promise.all([
        api.projectBuilds(projectId),
        api.repos(projectId),
        Promise.all(envIds.map((id) => api.deployments(id).then((list) => ({ id, list })))),
      ]);
      // Code that arrived without a build (creation, manual deploy), plus anything that failed.
      // The deploy that follows a good build is already told by the build's card.
      const extra = deploys.flatMap(({ id, list }) =>
        list
          .filter((d) => !["database", "modules", "backup", "restore", "editor", "upgrade", "commit", "idle_stop"].includes(d.trigger))
          .filter((d) => (d.trigger === "build" ? d.status === "failed" : d.commit_sha || d.status !== "success"))
          .map((d) => fromDeploy(id, d)),
      );
      setRepos(linked);
      setCards([...builds.map(fromBuild), ...extra].sort((a, b) => b.at.localeCompare(a.at)));
    } catch (err) {
      onError(err);
    }
  }, [projectId, ids, onError]);

  useEffect(() => {
    load();
    const t = setInterval(load, 5000);
    return () => clearInterval(t);
  }, [load]);

  const web = (repoId: string | null) => {
    const r = repos.find((x) => x.id === repoId) ?? repos[0];
    return r?.repo_url.replace(/\.git$/, "");
  };

  const rebuild = (env: Environment) => api.startBuild(env.id).then(load).catch(onError);

  const rows = envs
    .filter((e) => e.branch.toLowerCase().includes(filter.toLowerCase()))
    .sort((a, b) => ORDER[a.stage] - ORDER[b.stage]);
  const shown = cards?.find((c) => c.id === open);

  return (
    <div className="board">
      <div className="board-head">
        <input placeholder="Filter branches..." value={filter} onChange={(e) => setFilter(e.target.value)} />
        <h3>Builds</h3>
      </div>
      {cards === undefined && <p className="muted pad">Cargando...</p>}
      {rows.map((env) => {
        const mine = (cards ?? []).filter((c) => c.envId === env.id);
        const live = env.status === "running";
        const latestGood = mine.find((c) => c.status === "success")?.id;
        return (
          <div key={env.id}>
            <div className="board-row">
              <div className="board-branch">
                <b>{env.branch}</b>
                <span className="muted">{env.stage}</span>
                <span className="links">
                  {live && (
                    <button className="link" onClick={() => openConnect(env.id, onError)}>
                      Connect
                    </button>
                  )}
                  {web(null) && (
                    <a href={`${web(null)}/tree/${env.branch}`} target="_blank" rel="noreferrer">
                      Github
                    </a>
                  )}
                  {live && (
                    <button className="link" onClick={() => rebuild(env)}>
                      Rebuild
                    </button>
                  )}
                </span>
              </div>
              <div className="board-cards">
                {cards && mine.length === 0 && <span className="muted pad">Sin builds todavia.</span>}
                {mine.slice(0, 8).map((c) => (
                  <div
                    key={c.id}
                    className={`bcard ${c.status} ${c.id === open ? "sel" : ""}`}
                    onClick={() => setOpen(c.id === open ? null : c.id)}
                  >
                    <b className="title">{c.message ?? `${c.trigger} ${c.sha?.slice(0, 7) ?? ""}`}</b>
                    <span className="muted">{c.author ? `por ${c.author}` : c.trigger}</span>
                    <span className="muted row between">
                      <span>{new Date(c.at).toLocaleString()}</span>
                      <span>{duration(c)}</span>
                    </span>
                    <span className="row between foot">
                      <span className="muted">
                        {c.status === "failed" ? "fallo" : busyState(c.status) ? "construyendo..." : "OK"}
                        {c.sha && web(c.repoId) && (
                          <>
                            {" · "}
                            <a
                              href={`${web(c.repoId)}/commit/${c.sha}`}
                              target="_blank"
                              rel="noreferrer"
                              onClick={(e) => e.stopPropagation()}
                            >
                              {c.sha.slice(0, 7)}
                            </a>
                          </>
                        )}
                      </span>
                      {live && c.id === latestGood && (
                        <button
                          className="connect small"
                          onClick={(e) => {
                            e.stopPropagation();
                            openConnect(env.id, onError);
                          }}
                        >
                          Connect
                        </button>
                      )}
                    </span>
                  </div>
                ))}
              </div>
            </div>
            {shown && shown.envId === env.id && (
              <div className="board-detail">
                {shown.summary && <div className={shown.status === "failed" ? "error" : "muted"}>{shown.summary}</div>}
                <LogActions
                  name={`${env.name}-${shown.sha?.slice(0, 7) ?? shown.id.slice(0, 8)}`}
                  load={() => api.report(env.id, shown.id)}
                  onError={onError}
                />
                <pre className={`logs ${shown.status === "failed" ? "error-log" : ""}`}>
                  {shown.detail || (busyState(shown.status) ? "en curso..." : "(sin salida)")}
                </pre>
              </div>
            )}
          </div>
        );
      })}
    </div>
  );
}
