import { FormEvent, useCallback, useEffect, useState } from "react";
import { api, Me, ProjectSummary, UnauthorizedError } from "./api";
import { ROLE_LABEL } from "./access";
import Accounts from "./Accounts";
import SmtpSettings from "./SmtpSettings";
import ChangePassword from "./ChangePassword";
import Icon from "./icons";

interface Props {
  onOpen: (id: string) => void;
  onLogout: () => void;
}

export default function ProjectsPage({ onOpen, onLogout }: Props) {
  const [projects, setProjects] = useState<ProjectSummary[] | undefined>(undefined);
  const [me, setMe] = useState<Me | undefined>(undefined);
  const [name, setName] = useState("");
  const [version, setVersion] = useState("17.0");
  const [branch, setBranch] = useState("main");
  const [email, setEmail] = useState("");
  const [password, setPassword] = useState("");
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState("");
  const [notice, setNotice] = useState<{ project: string; password: string } | null>(null);

  const fail = useCallback(
    (err: unknown) => {
      if (err instanceof UnauthorizedError) onLogout();
      else setError((err as Error).message);
    },
    [onLogout],
  );

  const load = useCallback(async () => {
    try {
      const [list, who] = await Promise.all([api.projects(), api.me()]);
      setProjects(list);
      setMe(who);
    } catch (err) {
      fail(err);
    }
  }, [fail]);

  useEffect(() => {
    load();
  }, [load]);

  const create = async (e: FormEvent) => {
    e.preventDefault();
    setBusy(true);
    setError("");
    try {
      const r = await api.createProject(name.trim(), version, branch.trim() || "main", email.trim(), password);
      setNotice({ project: r.project.name, password: r.admin_password });
      setName("");
      setPassword("");
      await load();
    } catch (err) {
      fail(err);
    } finally {
      setBusy(false);
    }
  };

  return (
    <>
      <div className="topbar">
        <span className="brand">
          <Icon name="box" size={20} /> Odoo Community
        </span>
        <span className="spacer" />
        <ChangePassword onLogout={onLogout} />
        <button className="link light" onClick={onLogout}>
          <Icon name="logout" /> Salir
        </button>
      </div>
      <div className="container">
        <h2>Proyectos</h2>
        {error && <p className="error">{error}</p>}
        {notice && (
          <div className="card notice">
            <b>Proyecto {notice.project} creado.</b>
            <span>
              Contrasena maestra de Odoo (guardala, no se vuelve a mostrar): <code>{notice.password}</code>
            </span>
            <button className="link" onClick={() => setNotice(null)}>
              Entendido
            </button>
          </div>
        )}
        {me?.can_create && (
        <form className="card create" onSubmit={create}>
          <h3>Nuevo proyecto</h3>
          <input
            placeholder="nombre del proyecto (a-z, 0-9, -)"
            value={name}
            onChange={(e) => setName(e.target.value)}
            required
          />
          <select value={version} onChange={(e) => setVersion(e.target.value)}>
            <option>16.0</option>
            <option>17.0</option>
            <option>18.0</option>
            <option>19.0</option>
            <option>20.0</option>
          </select>
          <input
            placeholder="rama de produccion"
            value={branch}
            onChange={(e) => setBranch(e.target.value)}
          />
          <input
            type="email"
            placeholder="email del admin de Odoo"
            value={email}
            onChange={(e) => setEmail(e.target.value)}
            required
          />
          <input
            type="password"
            placeholder="contrasena del admin (min. 8)"
            value={password}
            onChange={(e) => setPassword(e.target.value)}
            autoComplete="new-password"
            minLength={8}
            required
          />
          <button disabled={busy}>{busy ? "Creando (puede tardar)..." : "Crear proyecto"}</button>
        </form>
        )}
        {projects === undefined && <p className="muted">Cargando...</p>}
        {projects?.length === 0 && <p className="muted">Aun no estas en ningun proyecto.</p>}
        <div className="project-grid">
          {projects?.map((p) => (
            <button key={p.id} className="project" onClick={() => onOpen(p.id)}>
              <span className="project-head">
                <span className="env-icon">
                  <Icon name="box" size={20} />
                </span>
                <b>{p.name}</b>
                <span className="chip">Odoo {p.odoo_version}</span>
                <span className="chip">{ROLE_LABEL[p.role]}</span>
              </span>
              <span className="project-envs">
                {p.environments.map((e) => (
                  <span key={e.id} className="project-env">
                    <span className={`dot ${e.status}`} /> {e.branch}
                  </span>
                ))}
              </span>
            </button>
          ))}
        </div>
        {me?.is_admin && <Accounts onError={fail} />}
        {me?.is_admin && <SmtpSettings onError={fail} />}
      </div>
    </>
  );
}
