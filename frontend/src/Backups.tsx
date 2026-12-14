import { useCallback, useEffect, useState } from "react";
import { api, Backup, Environment } from "./api";

interface Props {
  env: Environment;
  projectId: string;
  onStarted: (targetId: string) => void;
  onError: (err: unknown) => void;
}

const KIND = { manual: "Manual", daily: "Diario", pre_restore: "Antes de restaurar" };

const size = (kb: number) => (kb >= 1024 ? `${(kb / 1024).toFixed(1)} MB` : `${kb} KB`);

export default function Backups({ env, projectId, onStarted, onError }: Props) {
  const [items, setItems] = useState<Backup[] | undefined>(undefined);
  const [envs, setEnvs] = useState<Environment[]>([]);
  const [targets, setTargets] = useState<Record<string, string>>({});
  const [busy, setBusy] = useState(false);
  const running = env.status === "running";

  const load = useCallback(async () => {
    try {
      const [b, p] = await Promise.all([api.backups(env.id), api.project(projectId)]);
      setItems(b);
      setEnvs(p.environments);
    } catch (err) {
      onError(err);
    }
  }, [env.id, projectId, onError]);

  useEffect(() => {
    load();
    const t = setInterval(load, 5000);
    return () => clearInterval(t);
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

  const restore = (b: Backup) => {
    const targetId = targets[b.id] ?? env.id;
    const target = envs.find((e) => e.id === targetId);
    if (!target) return;
    const warning =
      `Reemplazar TODOS los datos de ${target.branch} (${target.stage}) con el respaldo del ` +
      `${new Date(b.created_at).toLocaleString()}? Antes se guarda un respaldo de lo que hay ahora.`;
    if (!confirm(warning)) return;
    guarded(async () => {
      await api.restoreBackup(env.id, b.id, targetId);
      onStarted(targetId);
    });
  };

  return (
    <div className="card">
      <div className="row between">
        <h3>Respaldos</h3>
        <button disabled={busy || !running || !!env.activity} onClick={() => guarded(() => api.createBackup(env.id))}>
          Respaldar ahora
        </button>
      </div>
      <p className="muted">
        Base de datos y archivos.{" "}
        {env.stage === "production"
          ? "Produccion se respalda sola cada dia: se conservan 7 diarios, 4 semanales y 3 mensuales."
          : "Este entorno solo se respalda cuando lo pides."}{" "}
        Se guardan en este mismo servidor.
      </p>
      {items === undefined && <p className="muted">Cargando...</p>}
      {items?.length === 0 && <p className="muted">Todavia no hay respaldos.</p>}
      {items?.map((b) => (
        <div key={b.id} className="backup row between">
          <div>
            <span className={`dot ${b.status === "running" ? "queued" : b.status}`} />
            <b>{new Date(b.created_at).toLocaleString()}</b>{" "}
            <span className="muted">
              {KIND[b.kind]} · {b.status === "running" ? "en curso..." : b.status === "failed" ? "fallo" : size(b.size_kb)}
            </span>
            {b.detail && <div className="error">{b.detail}</div>}
          </div>
          {b.status !== "running" && (
            <div className="row">
              {b.status === "success" && (
                <>
                  <span className="muted">Restaurar en</span>
                  <select value={targets[b.id] ?? env.id} onChange={(e) => setTargets({ ...targets, [b.id]: e.target.value })}>
                    {envs
                      .filter((e) => e.status === "running")
                      .map((e) => (
                        <option key={e.id} value={e.id}>
                          {e.branch} ({e.stage})
                        </option>
                      ))}
                  </select>
                  <button disabled={busy} onClick={() => restore(b)}>
                    Restaurar
                  </button>
                </>
              )}
              <button
                className="link"
                disabled={busy}
                onClick={() => {
                  if (confirm("Eliminar este respaldo?")) guarded(() => api.deleteBackup(env.id, b.id));
                }}
              >
                Eliminar
              </button>
            </div>
          )}
        </div>
      ))}
    </div>
  );
}
