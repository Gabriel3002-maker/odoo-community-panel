import { useCallback, useEffect, useState } from "react";
import { api, Backup, BackupSchedule, Environment, Storage } from "./api";
import CloudStorage from "./CloudStorage";
import { can, Role } from "./access";

interface Props {
  env: Environment;
  projectId: string;
  role: Role;
  onStarted: (targetId: string) => void;
  onError: (err: unknown) => void;
}

const KIND = { manual: "Manual", daily: "Diario", scheduled: "Programado", pre_restore: "Antes de restaurar" };

const size = (kb: number) =>
  kb >= 1024 * 1024 ? `${(kb / 1024 / 1024).toFixed(1)} GB` : kb >= 1024 ? `${(kb / 1024).toFixed(1)} MB` : `${kb} KB`;

const every = (hours: number) =>
  hours === 0 ? "Apagados" : hours === 1 ? "Cada hora" : hours === 24 ? "Cada dia" : `Cada ${hours} horas`;

// What is kept: everything of the last 24 hours, then 7 days, 4 weeks and 3 months (about 13 more).
const kept = (hours: number) => (hours >= 24 ? 14 : Math.ceil(24 / hours) + 13);

export default function Backups({ env, projectId, role, onStarted, onError }: Props) {
  const lead = role === "lead";
  const mayRestore = can(role, "restore", env.stage);
  const mayDelete = can(role, "develop", env.stage);
  const [items, setItems] = useState<Backup[] | undefined>(undefined);
  const [envs, setEnvs] = useState<Environment[]>([]);
  const [targets, setTargets] = useState<Record<string, string>>({});
  const [busy, setBusy] = useState(false);
  const [storage, setStorage] = useState<Storage | null>(null);
  const [schedule, setSchedule] = useState<BackupSchedule | null>(null);
  const [maxZip, setMaxZip] = useState(false);
  const running = env.status === "running";

  const load = useCallback(async () => {
    try {
      const [b, p, s, sc] = await Promise.all([
        api.backups(env.id),
        api.project(projectId),
        // Cloud storage and the schedule belong to whoever runs the project.
        lead ? api.storage(projectId) : Promise.resolve(null),
        can(role, "logs", env.stage) ? api.backupSchedule(env.id) : Promise.resolve(null),
      ]);
      setItems(b);
      setEnvs(p.environments);
      setStorage(s);
      setSchedule(sc);
    } catch (err) {
      onError(err);
    }
  }, [env.id, env.stage, projectId, role, lead, onError]);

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
    <>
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
          ? "Produccion se respalda sola. Se conserva todo lo de las ultimas 24 horas, y luego 7 diarios, 4 semanales y 3 mensuales."
          : "Este entorno solo se respalda cuando lo pides."}{" "}
        Se guardan en este servidor{storage ? " y en la nube" : ""}. Descargar da un zip que cualquier Odoo puede
        restaurar.
      </p>
      {schedule?.applies && (
        <div className="schedule">
          <label>
            Respaldo automatico{" "}
            <select
              value={schedule.hours}
              disabled={busy}
              onChange={(e) => guarded(() => api.setBackupSchedule(env.id, Number(e.target.value)))}
            >
              {schedule.choices.map((h) => (
                <option key={h} value={h}>
                  {every(h)}
                </option>
              ))}
            </select>
          </label>
          {(() => {
            const last = items?.find((b) => b.status === "success");
            if (schedule.hours === 0) return <p className="muted">No se hacen respaldos solos: solo los que pidas.</p>;
            return (
              <p className="muted">
                {storage ? "Cada uno se sube a la nube al terminar. " : "Conecta una nube abajo para que tambien se suban. "}
                {last
                  ? `Con el tamano actual (${size(last.size_kb)}) se llegan a usar unos ${size(last.size_kb * kept(schedule.hours))} en el servidor${storage ? " y otro tanto en la nube" : ""}.`
                  : ""}
                {schedule.hours < 6 && " Con tan poco intervalo, revisa que al servidor le sobre disco."}
              </p>
            );
          })()}
        </div>
      )}
      <label className="check">
        <input type="checkbox" checked={maxZip} onChange={(e) => setMaxZip(e.target.checked)} /> Compresion maxima al
        descargar
      </label>
      {maxZip && (
        <p className="muted">
          El zip sale mas pequeno (la base de datos va en LZMA) pero tarda mas en generarse. Odoo lo restaura igual; para
          abrirlo en tu PC usa 7-Zip, porque el explorador de Windows no lo abre.
        </p>
      )}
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
            {b.remote_status === "uploading" && <div className="muted">Subiendo a la nube...</div>}
            {b.remote_status === "done" && <div className="muted">En la nube: {b.remote}</div>}
            {b.remote_status === "failed" && <div className="error">No se subio a la nube: {b.remote_detail}</div>}
          </div>
          {b.status !== "running" && (
            <div className="row">
              {b.status === "success" && (
                <>
                  {mayRestore && (
                    <>
                      <span className="muted">Restaurar en</span>
                      <select value={targets[b.id] ?? env.id} onChange={(e) => setTargets({ ...targets, [b.id]: e.target.value })}>
                        {envs
                          .filter((e) => e.status === "running" && can(role, "restore", e.stage))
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
                  <button className="secondary" disabled={busy} onClick={() => guarded(() => api.downloadBackup(env.id, b.id, maxZip))}>
                    Descargar
                  </button>
                  {lead && storage && (b.remote_status === "" || b.remote_status === "failed") && (
                    <button className="secondary" disabled={busy} onClick={() => guarded(() => api.uploadBackup(env.id, b.id))}>
                      Subir a la nube
                    </button>
                  )}
                </>
              )}
              {mayDelete && (
              <button
                className="link"
                disabled={busy}
                onClick={() => {
                  const where = b.remote_status === "done" ? " Tambien se borra su copia en la nube." : "";
                  if (confirm(`Eliminar este respaldo?${where}`)) guarded(() => api.deleteBackup(env.id, b.id));
                }}
              >
                Eliminar
              </button>
              )}
            </div>
          )}
        </div>
      ))}
    </div>
    {lead && <CloudStorage projectId={projectId} storage={storage} onChange={load} onError={onError} />}
    </>
  );
}
