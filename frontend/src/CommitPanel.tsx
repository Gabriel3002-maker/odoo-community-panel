import { useEffect, useState } from "react";
import { api, Environment, GitRepo } from "./api";

interface Props {
  env: Environment;
  unsaved: number;
  onClose: () => void;
  onDone: (message: string) => void;
}

const STATUS: Record<string, string> = { M: "M", D: "D", "??": "N", A: "N" };

export default function CommitPanel({ env, unsaved, onClose, onDone }: Props) {
  const [repos, setRepos] = useState<GitRepo[] | undefined>(undefined);
  const [repoId, setRepoId] = useState("");
  const [skipped, setSkipped] = useState<Set<string>>(new Set());
  const [message, setMessage] = useState("");
  const [busy, setBusy] = useState(false);
  const [problem, setProblem] = useState("");

  useEffect(() => {
    api
      .gitChanges(env.id)
      .then((list) => {
        setRepos(list);
        setRepoId((list.find((r) => r.changes.length) ?? list[0])?.repo_id ?? "");
      })
      .catch((err) => {
        setRepos([]);
        setProblem((err as Error).message);
      });
  }, [env.id]);

  const repo = repos?.find((r) => r.repo_id === repoId);
  const chosen = repo?.changes.filter((c) => !skipped.has(c.path)).map((c) => c.path) ?? [];

  const toggle = (path: string) => {
    const next = new Set(skipped);
    if (!next.delete(path)) next.add(path);
    setSkipped(next);
  };

  const push = async () => {
    if (!repo) return;
    const warning =
      env.stage === "production"
        ? `Vas a subir a la rama ${repo.branch}, que es PRODUCCION: se construira y desplegara. Continuar?`
        : `Subir ${chosen.length} archivo(s) a la rama ${repo.branch} de ${repo.dir}?`;
    if (!confirm(warning)) return;
    setBusy(true);
    setProblem("");
    try {
      const { sha, branch } = await api.gitCommit(env.id, repo.repo_id, message, chosen);
      onDone(`Subido ${sha.slice(0, 7)} a ${branch}. El panel lo detecta en cerca de un minuto.`);
    } catch (err) {
      setProblem((err as Error).message);
      setBusy(false);
    }
  };

  return (
    <div className="ide-commit">
      <div className="ide-title">
        <span>COMMIT Y PUSH</span>
        <button onClick={onClose} aria-label="Cerrar">
          ×
        </button>
      </div>
      {repos === undefined && <p className="ide-hint">Buscando cambios...</p>}
      {repos?.length === 0 && !problem && <p>Este entorno no tiene repositorios desplegados.</p>}
      {repos && repos.length > 1 && (
        <select value={repoId} onChange={(e) => setRepoId(e.target.value)}>
          {repos.map((r) => (
            <option key={r.repo_id} value={r.repo_id}>
              {r.dir} ({r.changes.length})
            </option>
          ))}
        </select>
      )}
      {repo && (
        <>
          <span>
            {repo.dir} → rama <b>{repo.branch}</b>
          </span>
          {unsaved > 0 && <p className="problem">Hay {unsaved} archivo(s) sin guardar: no entran en el commit.</p>}
          {!repo.has_token && (
            <p className="problem">
              Este repositorio no tiene token. Agrega en Settings uno con permiso "Contents: read and write".
            </p>
          )}
          {repo.changes.length === 0 ? (
            <p>No hay cambios guardados que subir.</p>
          ) : (
            <>
              <textarea placeholder="Mensaje del commit" value={message} onChange={(e) => setMessage(e.target.value)} />
              <button className="primary" disabled={busy || !repo.has_token || !message.trim() || !chosen.length} onClick={push}>
                {busy ? "Subiendo..." : `Commit y push (${chosen.length})`}
              </button>
              {repo.changes.map((c) => (
                <label key={c.path}>
                  <input type="checkbox" checked={!skipped.has(c.path)} onChange={() => toggle(c.path)} />
                  <b title={c.status}>{STATUS[c.status] ?? c.status}</b>
                  {c.path}
                </label>
              ))}
              <span className="ide-hint">M modificado · N nuevo · D eliminado. Lo que no incluyas se borra en el proximo despliegue.</span>
            </>
          )}
        </>
      )}
      {problem && <p className="problem">{problem}</p>}
    </div>
  );
}
