import { useState } from "react";
import { api, Deployment, Environment } from "./api";
import LogActions from "./LogActions";

// Versions the panel can run, oldest first.
const VERSIONS = ["16.0", "17.0", "18.0", "19.0", "20.0"];

const STATUS: Record<string, string> = { running: "en curso...", success: "migro sin errores", failed: "fallo" };

interface Props {
  env: Environment;
  jobs: Deployment[];
  onStarted: () => void;
  onError: (err: unknown) => void;
}

export default function Upgrade({ env, jobs, onStarted, onError }: Props) {
  const [busy, setBusy] = useState(false);
  const target = VERSIONS[VERSIONS.indexOf(env.odoo_version) + 1];
  const tests = jobs.filter((j) => j.trigger === "upgrade");

  const start = async () => {
    setBusy(true);
    try {
      await api.upgradeTest(env.id);
      onStarted();
    } catch (err) {
      onError(err);
    } finally {
      setBusy(false);
    }
  };

  return (
    <div className="card">
      <h3>Upgrade de version</h3>
      {target ? (
        <>
          <p>
            Prueba la migracion de <b>Odoo {env.odoo_version}</b> a <b>Odoo {target}</b> sobre una copia de la base de
            datos. Este entorno no se modifica y la copia se borra al terminar.
          </p>
          <p className="muted">
            Usa OpenUpgrade (OCA), no el servicio oficial de Odoo (que es solo Enterprise). Tus modulos propios tienen que
            estar portados a {target}. Puede tardar bastante; los builds esperan mientras tanto.
          </p>
          <button disabled={busy || env.status !== "running" || !!env.activity} onClick={start}>
            Probar upgrade a {target}
          </button>
        </>
      ) : (
        <p>Odoo {env.odoo_version} es la version mas nueva que soporta el panel: no hay a que actualizar.</p>
      )}
      {tests.map((j) => (
        <div key={j.id} className="backup">
          <span className={`dot ${j.status}`} />
          <b>{new Date(j.created_at).toLocaleString()}</b> <span className="muted">{STATUS[j.status]}</span>
          {j.status !== "running" && <LogActions name={`upgrade-${env.branch.replace(/\//g, "-")}`} load={() => api.report(env.id, j.id)} onError={onError} />}
        </div>
      ))}
    </div>
  );
}
