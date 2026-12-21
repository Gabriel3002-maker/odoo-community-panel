import { useEffect, useState } from "react";
import { Activity as Entry, api } from "./api";

const LABEL: Record<Entry["action"], string> = {
  deploy: "Despliegue",
  merge: "Fusión",
  branch: "Rama nueva",
  backup: "Respaldo",
  restore: "Restauración",
  shell: "Terminal",
  env_created: "Entorno creado",
  env_deleted: "Entorno eliminado",
};

/** Who did what in the project, newest first. */
export default function Activity({ projectId, onError }: { projectId: string; onError: (err: unknown) => void }) {
  const [items, setItems] = useState<Entry[] | undefined>(undefined);

  useEffect(() => {
    let alive = true;
    const load = () =>
      api
        .activity(projectId)
        .then((r) => alive && setItems(r))
        .catch(onError);
    load();
    const t = setInterval(load, 15000);
    return () => {
      alive = false;
      clearInterval(t);
    };
  }, [projectId, onError]);

  if (!items) return <p className="muted pad">Cargando...</p>;
  return (
    <div className="container">
      <div className="card">
        <h3>Actividad del proyecto</h3>
        {items.length === 0 && <p className="muted">Todavía no hay nada registrado.</p>}
        <table className="table">
          <tbody>
            {items.map((a) => (
              <tr key={a.id}>
                <td className="muted" title={new Date(a.created_at).toLocaleString()}>
                  {new Date(a.created_at).toLocaleString()}
                </td>
                <td>
                  <b>{LABEL[a.action] ?? a.action}</b>
                </td>
                <td>{a.actor}</td>
                <td>{a.env_name ?? ""}</td>
                <td>{a.detail}</td>
              </tr>
            ))}
          </tbody>
        </table>
      </div>
    </div>
  );
}
