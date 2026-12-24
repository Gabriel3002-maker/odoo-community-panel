import { FormEvent, useCallback, useEffect, useState } from "react";
import { api, Repo, RepoTest } from "./api";

/** The findings of one test, a line each: OK, Falla or Aviso. */
function TestResult({ result }: { result: RepoTest }) {
  return (
    <>
      <p className={result.ok ? "repo-test-ok" : "repo-test-bad"}>
        <b>{result.ok ? "Todo lo que se puede comprobar funciona." : "Hay algo que arreglar."}</b>
      </p>
      <ul className="repo-test">
        {result.checks.map((c) => (
          <li key={c.name}>
            <b className={c.ok === true ? "ok" : c.ok === false ? "fail" : "warn"}>
              {c.ok === true ? "OK" : c.ok === false ? "Falla" : "Aviso"}
            </b>{" "}
            {c.name}: <span className="muted">{c.detail}</span>
          </li>
        ))}
      </ul>
    </>
  );
}

interface FormProps {
  repo?: Repo;
  busy: boolean;
  onSubmit: (v: { repo_url: string; branch: string; token?: string; run_tests: boolean; addons_dir: string }) => void;
  onCancel: () => void;
}

function RepoForm({ repo, busy, onSubmit, onCancel }: FormProps) {
  const [url, setUrl] = useState(repo?.repo_url ?? "");
  const [branch, setBranch] = useState(repo?.branch ?? "main");
  const [token, setToken] = useState("");
  const [runTests, setRunTests] = useState(repo?.run_tests ?? false);
  const [addonsDir, setAddonsDir] = useState(repo?.addons_dir ?? "");

  const submit = (e: FormEvent) => {
    e.preventDefault();
    onSubmit({
      repo_url: url.trim(),
      branch: branch.trim() || "main",
      run_tests: runTests,
      addons_dir: addonsDir.trim(),
      ...(token ? { token } : {}),
    });
  };

  return (
    <form className="repo-form" onSubmit={submit}>
      <input
        placeholder="https://github.com/owner/repo"
        value={url}
        onChange={(e) => setUrl(e.target.value)}
        disabled={!!repo}
        required
      />
      <input placeholder="rama por defecto" value={branch} onChange={(e) => setBranch(e.target.value)} />
      <input
        type="password"
        placeholder={repo?.has_token ? "token (vacio = conservar)" : "token personal (repos privados / estado en commits)"}
        value={token}
        onChange={(e) => setToken(e.target.value)}
        autoComplete="off"
      />
      <input
        placeholder="carpeta de modulos (vacio = buscar en todo el repo, ej. apps/odoo/addons)"
        value={addonsDir}
        onChange={(e) => setAddonsDir(e.target.value)}
        autoComplete="off"
      />
      <label className="check">
        <input type="checkbox" checked={runTests} onChange={(e) => setRunTests(e.target.checked)} />
        Ejecutar los tests de este repo en cada build (mas lento)
      </label>
      <div className="row">
        <button disabled={busy}>Guardar</button>
        <button type="button" className="link" onClick={onCancel}>
          Cancelar
        </button>
      </div>
    </form>
  );
}

export default function ReposSettings({ projectId, onError }: { projectId: string; onError: (e: unknown) => void }) {
  const [repos, setRepos] = useState<Repo[] | undefined>(undefined);
  const [adding, setAdding] = useState(false);
  const [editingId, setEditingId] = useState<string | null>(null);
  const [busy, setBusy] = useState(false);
  // What each repository's "Probar" found; "running" while it asks GitHub.
  const [tests, setTests] = useState<Record<string, RepoTest | "running">>({});

  const test = async (repoId: string) => {
    setTests((t) => ({ ...t, [repoId]: "running" }));
    try {
      const result = await api.testRepo(projectId, repoId);
      setTests((t) => ({ ...t, [repoId]: result }));
    } catch (err) {
      setTests((t) => {
        const rest = { ...t };
        delete rest[repoId];
        return rest;
      });
      onError(err);
    }
  };

  const load = useCallback(async () => {
    try {
      setRepos(await api.repos(projectId));
    } catch (err) {
      onError(err);
    }
  }, [projectId, onError]);

  useEffect(() => {
    load();
  }, [load]);

  const guarded = async (fn: () => Promise<unknown>) => {
    setBusy(true);
    try {
      await fn();
      await load();
    } catch (err) {
      onError(err);
    } finally {
      setBusy(false);
    }
  };

  return (
    <div className="card repo">
      <div className="row between">
        <h3>Repositorios de GitHub</h3>
        <button disabled={busy} onClick={() => setAdding(true)}>
          Anadir repositorio
        </button>
      </div>
      <p className="muted">
        Cada entorno usa la rama que lleva su nombre en cada repo; si el repo no la tiene, usa la rama por defecto.
      </p>
      {repos === undefined && <p className="muted">Cargando...</p>}
      {repos?.length === 0 && !adding && <p className="muted">Enlaza uno o mas repositorios con tus modulos.</p>}
      {adding && (
        <RepoForm
          busy={busy}
          onCancel={() => setAdding(false)}
          onSubmit={(v) =>
            guarded(async () => {
              await api.addRepo(projectId, v);
              setAdding(false);
            })
          }
        />
      )}
      {repos?.map((r) => (
        <div key={r.id} className="repo-item">
          {editingId === r.id ? (
            <RepoForm
              repo={r}
              busy={busy}
              onCancel={() => setEditingId(null)}
              onSubmit={({ branch, token, run_tests, addons_dir }) =>
                guarded(async () => {
                  await api.updateRepo(projectId, r.id, { branch, token, run_tests, addons_dir });
                  setEditingId(null);
                })
              }
            />
          ) : (
            <>
              <div className="row between">
                <div>
                  <b>{r.repo_url.replace("https://github.com/", "").replace(/\.git$/, "")}</b>{" "}
                  <span className="badge">{r.branch}</span> {r.has_token && <span className="badge">token</span>}{" "}
                  {r.run_tests && <span className="badge">tests</span>}{" "}
                  {r.addons_dir && <span className="badge">{r.addons_dir}</span>}
                </div>
                <div className="row">
                  <button className="link" disabled={tests[r.id] === "running"} onClick={() => test(r.id)}>
                    {tests[r.id] === "running" ? "Probando..." : "Probar"}
                  </button>
                  <button className="link" onClick={() => setEditingId(r.id)}>
                    Editar
                  </button>
                  <button
                    className="link"
                    onClick={() => {
                      if (confirm(`Quitar ${r.dir}? Los addons ya desplegados se mantienen.`))
                        guarded(() => api.removeRepo(projectId, r.id));
                    }}
                  >
                    Quitar
                  </button>
                </div>
              </div>
              {typeof tests[r.id] === "object" && <TestResult result={tests[r.id] as RepoTest} />}
              <details>
                <summary>Webhook de GitHub de {r.dir}</summary>
                <p className="muted">
                  En el repo: Settings, Webhooks, Add webhook. Content type: application/json. Evento: push. Cada push
                  construye la rama; si hay un entorno con esa rama y el build pasa, se despliega.
                </p>
                <p>
                  Payload URL: <code>{r.webhook_url}</code>
                </p>
                <p>
                  Secret: <code>{r.webhook_secret}</code>
                </p>
              </details>
            </>
          )}
        </div>
      ))}
    </div>
  );
}
