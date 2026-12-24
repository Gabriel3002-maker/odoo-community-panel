import { useCallback, useEffect, useState } from "react";
import { api, Environment, Me, Project, Stage, UnauthorizedError } from "./api";
import { can, Role } from "./access";
import { confirmByName } from "./confirmByName";
import Activity from "./Activity";
import Team from "./Team";
import BranchPicker from "./BranchPicker";
import BuildsBoard from "./BuildsBoard";
import EnvPane from "./EnvPane";
import Icon from "./icons";
import ReposSettings from "./ReposSettings";

interface Props {
  projectId: string;
  onBack: () => void;
  onLogout: () => void;
}

const STAGES: { stage: Stage; label: string }[] = [
  { stage: "production", label: "PRODUCTION" },
  { stage: "staging", label: "STAGING" },
  { stage: "development", label: "DEVELOPMENT" },
];

const ACTIVITY = { queued: "En cola", building: "Reconstruyendo", deploying: "Desplegando" };

export default function ProjectView({ projectId, onBack, onLogout }: Props) {
  const [project, setProject] = useState<Project | undefined>(undefined);
  const [envs, setEnvs] = useState<Environment[]>([]);
  const [selected, setSelected] = useState<string | null>(null);
  const [role, setRole] = useState<Role>("consultant");
  const [me, setMe] = useState<Me | undefined>(undefined);
  const [tab, setTab] = useState<"branches" | "builds" | "activity" | "team" | "settings">("branches");
  const [filter, setFilter] = useState("");
  const [adding, setAdding] = useState<Exclude<Stage, "production"> | null>(null);
  const [error, setError] = useState("");

  const fail = useCallback(
    (err: unknown) => {
      if (err instanceof UnauthorizedError) onLogout();
      else setError((err as Error).message);
    },
    [onLogout],
  );

  const load = useCallback(async () => {
    try {
      const r = await api.project(projectId);
      setProject(r.project);
      setRole(r.role);
      setEnvs(r.environments);
      setSelected((cur) => cur ?? r.environments.find((e) => e.stage === "production")?.id ?? null);
    } catch (err) {
      fail(err);
    }
  }, [projectId, fail]);

  useEffect(() => {
    load();
    api.me().then(setMe).catch(() => {});
  }, [load]);

  // An error belongs to the screen where it happened.
  useEffect(() => setError(""), [tab, selected]);

  // Commits arrive at any time: keep the branch list current, faster while something is going on.
  const working = envs.some((e) => e.status === "provisioning" || e.activity);
  useEffect(() => {
    const t = setInterval(load, working ? 4000 : 10000);
    return () => clearInterval(t);
  }, [working, load]);

  const current = envs.find((e) => e.id === selected);
  const visible = envs.filter((e) => e.branch.toLowerCase().includes(filter.toLowerCase()));

  return (
    <>
      <div className="topbar">
        <button className="link light" onClick={onBack}>
          <Icon name="back" /> Proyectos
        </button>
        <span className="crumb">/</span>
        <b>{project?.name ?? "..."}</b>
        <nav className="tabs-top">
          {(["branches", "builds", "activity", "team", "settings"] as const)
            .filter((t) =>
              t === "builds" || t === "activity" ? can(role, "logs", "") : t === "team" || t === "settings" ? role === "lead" : true,
            )
            .map((t) => (
              <button key={t} className={tab === t ? "active" : ""} onClick={() => setTab(t)}>
                {{ branches: "Branches", builds: "Builds", activity: "Actividad", team: "Equipo", settings: "Settings" }[t]}
              </button>
            ))}
        </nav>
        <span className="spacer" />
        <button className="link light" onClick={onLogout}>
          <Icon name="logout" /> Salir
        </button>
      </div>

      {error && (
        <p className="error pad">
          {error}{" "}
          <button className="link" onClick={() => setError("")}>
            cerrar
          </button>
        </p>
      )}

      {tab === "branches" && (
        <div className="layout">
          <aside className="sidebar">
            <input
              className="filter"
              placeholder="Filter branches..."
              value={filter}
              onChange={(e) => setFilter(e.target.value)}
            />
            {STAGES.map(({ stage, label }) => (
              <div key={stage}>
                <div className="stage-head">
                  <span>{label}</span>
                  {stage !== "production" && can(role, stage === "staging" ? "manage" : "createDev", "") && (
                    <button className="plus" title="Nuevo entorno" onClick={() => setAdding(stage)}>
                      +
                    </button>
                  )}
                </div>
                {visible
                  .filter((e) => e.stage === stage)
                  .map((e) => (
                    <div
                      key={e.id}
                      className={`branch-item ${e.id === selected ? "sel" : ""}`}
                      onClick={() => setSelected(e.id)}
                    >
                      <span className={`dot ${e.live_status ?? e.status}`} />
                      <span className="name" title={e.branch}>
                        {e.branch}
                      </span>
                      <span className="spacer" />
                      {e.activity ? (
                        <span className={`spinner ${e.activity === "queued" ? "still" : ""}`} title={ACTIVITY[e.activity]} />
                      ) : (
                        e.last_build === "failed" && (
                          <span className="alert" title="El ultimo build fallo">
                            ▲
                          </span>
                        )
                      )}
                    </div>
                  ))}
                {stage !== "production" && adding === stage && (
                  <BranchPicker
                    projectId={projectId}
                    stage={stage}
                    used={envs.map((e) => e.branch)}
                    onCancel={() => setAdding(null)}
                    onCreated={(env) => {
                      setSelected(env.id);
                      load();
                    }}
                    onDone={() => setAdding(null)}
                    onError={fail}
                  />
                )}
              </div>
            ))}
          </aside>
          <main className="main">
            {current ? (
              <EnvPane
                key={current.id}
                env={current}
                projectId={projectId}
                role={role}
                onChanged={load}
                onDeleted={() => {
                  setSelected(null);
                  load();
                }}
                onError={fail}
              />
            ) : (
              <p className="muted">Selecciona un entorno.</p>
            )}
          </main>
        </div>
      )}

      {tab === "team" && role === "lead" && (
        <div className="container">
          <Team projectId={projectId} admin={!!me?.is_admin} onError={fail} />
        </div>
      )}

      {tab === "builds" && <BuildsBoard projectId={projectId} envs={envs} onError={fail} />}

      {tab === "activity" && can(role, "logs", "") && <Activity projectId={projectId} onError={fail} />}

      {tab === "settings" && project && role === "lead" && (
        <div className="container">
          <ReposSettings projectId={projectId} onError={fail} />
          <div className="card">
            <h3>Zona peligrosa</h3>
            <p className="muted">Elimina el proyecto, todos sus entornos y sus datos.</p>
            <button
              className="danger"
              onClick={async () => {
                if (
                  !confirmByName(
                    `Eliminar el proyecto ${project.name}, TODOS sus entornos, sus bases de datos y sus respaldos.`,
                    project.name,
                  )
                )
                  return;
                try {
                  await api.deleteProject(projectId);
                  onBack();
                } catch (err) {
                  fail(err);
                }
              }}
            >
              Eliminar proyecto
            </button>
          </div>
        </div>
      )}
    </>
  );
}
