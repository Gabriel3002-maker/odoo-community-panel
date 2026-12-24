import { lazy, Suspense, useCallback, useEffect, useState } from "react";
import { openConnect } from "./connect";
import Backups from "./Backups";
import Monitor from "./Monitor";
import Shell from "./Shell";
import SshAccessCard from "./SshAccess";
import Upgrade from "./Upgrade";
import History from "./History";
import BranchNotice from "./BranchNotice";
import IdleStop from "./IdleStop";
import Icon from "./icons";
import LogActions from "./LogActions";
import MergeCard from "./MergeCard";
import { api, Build, Deployment, Environment, Repo } from "./api";
import { can, Role } from "./access";
import { confirmByName } from "./confirmByName";

// The code editor is large: it is only downloaded when its tab is opened.
const Editor = lazy(() => import("./Editor"));

interface Props {
  env: Environment;
  projectId: string;
  role: Role;
  onChanged: () => void;
  onDeleted: () => void;
  onError: (err: unknown) => void;
}

type Tab = "history" | "shell" | "editor" | "monitor" | "logs" | "settings" | "backups" | "upgrade" | "ssh";
const TABS: Tab[] = ["history", "shell", "editor", "monitor", "logs", "backups", "upgrade", "ssh", "settings"];

export default function EnvPane({ env, projectId, role, onChanged, onDeleted, onError }: Props) {
  const allowed = (a: Parameters<typeof can>[1]) => can(role, a, env.stage);
  // What each tab needs; the server enforces it, this only keeps out what would fail.
  const needs: Record<Tab, Parameters<typeof can>[1]> = {
    history: "logs",
    shell: "develop",
    editor: "develop",
    monitor: "logs",
    logs: "logs",
    backups: "backup",
    upgrade: "develop",
    ssh: "develop",
    settings: "develop",
  };
  const tabs = TABS.filter((t) => allowed(needs[t]));
  const [chosen, setTab] = useState<Tab | null>(null);
  const tab: Tab = chosen && tabs.includes(chosen) ? chosen : (tabs[0] ?? "history");
  const [builds, setBuilds] = useState<Build[]>([]);
  const [deps, setDeps] = useState<Deployment[]>([]);
  const [repos, setRepos] = useState<Repo[]>([]);
  const [logs, setLogs] = useState("");
  const [busy, setBusy] = useState(false);
  const [email, setEmail] = useState("");
  const [password, setPassword] = useState("");

  const status = env.live_status ?? env.status;

  const load = useCallback(async () => {
    // A consultant has no history to read.
    if (!can(role, "logs", env.stage)) return;
    try {
      const [b, d, r] = await Promise.all([api.builds(env.id), api.deployments(env.id), api.repos(projectId)]);
      setBuilds(b);
      setDeps(d);
      setRepos(r);
    } catch (err) {
      onError(err);
    }
  }, [env.id, env.stage, projectId, role, onError]);

  // Also reloads as soon as the branch list notices that a build started or ended.
  useEffect(() => {
    load();
  }, [load, env.activity]);

  // Builds can start on their own (a new commit), so keep looking even when idle.
  useEffect(() => {
    const t = setInterval(load, 15000);
    return () => clearInterval(t);
  }, [load]);

  const active =
    status === "provisioning" ||
    !!env.activity ||
    builds.some((b) => b.status === "running" || b.status === "queued") ||
    deps.some((d) => d.status === "running");
  useEffect(() => {
    if (!active) return;
    const t = setInterval(() => {
      load();
      onChanged();
    }, 3000);
    return () => clearInterval(t);
  }, [active, load, onChanged]);

  useEffect(() => {
    if (tab !== "logs") return;
    let alive = true;
    const run = () =>
      api
        .logs(env.id)
        .then((t) => alive && setLogs(t))
        .catch((e) => alive && setLogs(`(${(e as Error).message})`));
    run();
    const t = setInterval(run, 4000);
    return () => {
      alive = false;
      clearInterval(t);
    };
  }, [tab, env.id]);

  const guarded = async (fn: () => Promise<unknown>) => {
    setBusy(true);
    try {
      await fn();
      await load();
      onChanged();
    } catch (err) {
      onError(err);
    } finally {
      setBusy(false);
    }
  };

  const connect = () => openConnect(env.id, onError);

  const running = status === "running";

  return (
    <div>
      <header className="env-head">
        <span className="env-icon">
          <Icon name="branch" size={22} />
        </span>
        <div className="env-title">
          <h2 title={env.branch}>{env.branch}</h2>
          <div className="chips">
            <span className={`chip stage-${env.stage}`}>{env.stage}</span>
            <span className="chip">Odoo {env.odoo_version}</span>
            <span className="chip">
              <span className={`dot ${status}`} /> {status}
            </span>
            {running && (
              <a className="chip url" href={env.url} target="_blank" rel="noreferrer">
                {env.url.replace(/^https?:\/\//, "")}
              </a>
            )}
          </div>
          {env.activity && (
            <div className="working">
              <span className={`spinner ${env.activity === "queued" ? "still" : ""}`} />
              {env.activity === "queued"
                ? "En cola: espera a que termine el build anterior"
                : env.activity === "building"
                  ? "Reconstruyendo con los ultimos cambios..."
                  : "Desplegando..."}
            </div>
          )}
        </div>
        {allowed("connect") ? (
          running ? (
            <button className="connect" onClick={connect}>
              Connect <Icon name="external" />
            </button>
          ) : (
            <span className="connect off">Connect</span>
          )
        ) : (
          running && (
            <a className="connect" href={env.url} target="_blank" rel="noreferrer">
              Abrir Odoo <Icon name="external" />
            </a>
          )
        )}
        {!running && allowed("start") && !allowed("develop") && (
          <button
            className="connect"
            disabled={busy || status === "provisioning" || status === "failed"}
            onClick={() => guarded(() => api.start(env.id))}
          >
            Iniciar
          </button>
        )}
      </header>

      <BranchNotice env={env} />

      <nav className="tabs">
        {tabs.map((t) => (
          <button key={t} className={tab === t ? "active" : ""} onClick={() => setTab(t)}>
            <Icon name={t} />
            {t === "ssh" ? "SSH" : t[0].toUpperCase() + t.slice(1)}
          </button>
        ))}
      </nav>

      {tab === "history" && env.stage !== "development" && allowed("develop") && (
        <MergeCard env={env} projectId={projectId} onError={onError} />
      )}

      {tab === "history" && (
        <History
          env={env}
          builds={builds}
          deployments={deps}
          onConnect={connect}
          onRebuild={() => guarded(() => api.startBuild(env.id))}
          onError={onError}
        />
      )}

      {tab === "logs" && running && (
        <LogActions name={`${env.name}-odoo`} load={() => api.logs(env.id, 5000)} onError={onError} />
      )}
      {tab === "logs" && <pre className="logs tall">{running ? logs || "Cargando..." : "El entorno no esta en ejecucion."}</pre>}

      {(tab === "shell" || tab === "editor" || tab === "monitor") && !running && (
        <p className="muted">El entorno tiene que estar en ejecucion.</p>
      )}
      {tab === "shell" && running && <Shell key={env.id} env={env} />}
      {tab === "monitor" && running && <Monitor key={env.id} env={env} />}
      {tab === "editor" && running && (
        <Suspense fallback={<p className="muted">Cargando el editor...</p>}>
          <Editor
            key={env.id}
            env={env}
            onApplied={() => {
              setTab("history");
              load();
              onChanged();
            }}
            onError={onError}
          />
        </Suspense>
      )}

      {tab === "upgrade" && <Upgrade key={env.id} env={env} jobs={deps} onStarted={load} onError={onError} />}

      {tab === "ssh" && <SshAccessCard key={env.id} env={env} onError={onError} />}

      {tab === "backups" && (
        <Backups
          env={env}
          projectId={projectId}
          role={role}
          onStarted={(targetId) => {
            // The restore shows up in the history of the environment it writes to.
            if (targetId === env.id) setTab("history");
            load();
            onChanged();
          }}
          onError={onError}
        />
      )}

      {tab === "settings" && (
        <div className="settings">
          <section className="card">
          <h3>Base de datos</h3>
          <form
            className="row"
            onSubmit={(e) => {
              e.preventDefault();
              guarded(async () => {
                await api.createDatabase(env.id, email.trim(), password);
                setPassword("");
                setTab("history");
              });
            }}
          >
            <input
              type="email"
              placeholder="email del admin"
              value={email}
              onChange={(e) => setEmail(e.target.value)}
              required
            />
            <input
              type="password"
              placeholder="contrasena (min. 8)"
              value={password}
              onChange={(e) => setPassword(e.target.value)}
              autoComplete="new-password"
              minLength={8}
              required
            />
            <button disabled={busy || active || !running}>Crear base de datos</button>
          </form>
          <p className="muted">Solo si el entorno aun no tiene ninguna. CONNECT entra como administrador.</p>
          </section>
          <section className="card">
          <h3>Al subir cambios</h3>
          <label className="check">
            <input
              type="checkbox"
              checked={env.quick_update}
              disabled={busy}
              onChange={(e) => {
                const quick = e.target.checked;
                if (quick && env.stage === "production" && !confirm("Produccion se actualizara sin probar antes en un build. Continuar?"))
                  return;
                guarded(() => api.setMode(env.id, quick));
              }}
            />
            Solo actualizar (rapido): sin build previo, sobre la base que ya existe
          </label>
          <p className="muted">
            {env.quick_update
              ? "Cada commit actualiza esta base. Si falla, vuelve al codigo y la base anteriores."
              : "Cada commit se prueba primero en una base desechable y solo se despliega si pasa."}
          </p>
          </section>
          <IdleStop env={env} onError={onError} />
          <section className="card">
          <h3>Acciones</h3>
          <div className="row">
            <button className="secondary"
              disabled={busy || active || !running || repos.length === 0}
              onClick={() => {
                if (env.stage === "production" && !confirm("Instalar en produccion los modulos de tus repos? Odoo se detiene mientras tanto."))
                  return;
                guarded(async () => {
                  await api.installModules(env.id);
                  setTab("history");
                });
              }}
            >
              Instalar modulos del repo
            </button>
            <button className="secondary" disabled={busy || active || !running} onClick={() => guarded(() => api.deploy(env.id))}>
              Desplegar repos
            </button>
            <button className="secondary" disabled={busy || !running} onClick={() => guarded(() => api.startBuild(env.id))}>
              Construir todo
            </button>
            {env.stage === "staging" && (
              <button className="secondary"
                disabled={busy || !running}
                onClick={() => {
                  if (confirm("Reemplaza los datos de staging con una copia nueva de produccion?"))
                    guarded(() => api.refresh(env.id));
                }}
              >
                Refrescar desde produccion
              </button>
            )}
            {running ? (
              <button className="secondary" disabled={busy} onClick={() => guarded(() => api.stop(env.id))}>
                Detener
              </button>
            ) : (
              <button className="secondary" disabled={busy || status === "provisioning" || status === "failed"} onClick={() => guarded(() => api.start(env.id))}>
                Iniciar
              </button>
            )}
          </div>
          <p className="muted">
            URL: <code>{env.url}</code>
            {env.stage === "staging" && " · copia de produccion con correos y crons desactivados (neutralizada)."}
          </p>
          </section>
          {env.stage !== "production" && allowed("deleteEnv") && (
            <section className="card danger-zone">
              <h3>Zona peligrosa</h3>
              <p className="muted">Borra este entorno con su base de datos, archivos y respaldos.</p>
              <button
                className="danger"
                disabled={busy}
                onClick={() => {
                  if (
                    !confirmByName(
                      `Eliminar el entorno ${env.branch} con su base de datos, sus archivos y sus respaldos.`,
                      env.name,
                    )
                  )
                    return;
                  setBusy(true);
                  api
                    .removeEnvironment(env.id)
                    .then(onDeleted)
                    .catch(onError)
                    .finally(() => setBusy(false));
                }}
              >
                Eliminar entorno
              </button>
            </section>
          )}
        </div>
      )}
    </div>
  );
}
