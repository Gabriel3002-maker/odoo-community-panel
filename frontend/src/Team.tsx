import { FormEvent, useCallback, useEffect, useState } from "react";
import { api, Invite, Member } from "./api";
import { Role, ROLE_LABEL } from "./access";

interface Props {
  projectId: string;
  /** Only the panel's administrator names leaders. */
  admin: boolean;
  onError: (err: unknown) => void;
}

const WORKING: Role[] = ["developer", "consultant"];

const MEANING: Record<Role, string> = {
  lead: "Administra el proyecto: repositorios, produccion y equipo.",
  developer: "Trabaja en desarrollo y staging: shell, editor, commits y despliegues. No toca produccion.",
  consultant: "Usa staging y produccion con su propio usuario de Odoo y hace respaldos. No ve el codigo.",
};

export default function Team({ projectId, admin, onError }: Props) {
  const [members, setMembers] = useState<Member[] | undefined>(undefined);
  const [invites, setInvites] = useState<Invite[]>([]);
  const [email, setEmail] = useState("");
  const [role, setRole] = useState<Role>("developer");
  const [link, setLink] = useState("");
  const [mail, setMail] = useState(false);
  const [emails, setEmails] = useState("");
  const [sent, setSent] = useState<{ email: string; status: "sent" | "error"; message?: string }[] | undefined>(
    undefined,
  );
  const [busy, setBusy] = useState(false);
  const roles: Role[] = admin ? ["lead", ...WORKING] : WORKING;

  const load = useCallback(async () => {
    try {
      const r = await api.members(projectId);
      setMembers(r.members);
      setInvites(r.invites);
      setMail(r.mail);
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

  const add = (e: FormEvent) => {
    e.preventDefault();
    guarded(async () => {
      await api.addMember(projectId, email.trim(), role);
      setEmail("");
    });
  };

  const inviteMany = (e: FormEvent) => {
    e.preventDefault();
    const list = emails
      .split(/[\s,;]+/)
      .map((x) => x.trim())
      .filter(Boolean);
    guarded(async () => {
      const r = await api.inviteByEmail(projectId, list, role);
      setSent(r.results);
      // What could not be sent stays in the box to fix or retry.
      setEmails(r.results.filter((x) => x.status === "error").map((x) => x.email).join("\n"));
    });
  };

  const invite = () =>
    guarded(async () => {
      const r = await api.createInvite(projectId, role);
      setLink(`${window.location.origin}/?join=${r.token}`);
    });

  return (
    <div className="card">
      <h3>Equipo</h3>
      <p className="muted">{MEANING[role]}</p>
      <div className="row">
        <select value={role} onChange={(e) => setRole(e.target.value as Role)}>
          {roles.map((r) => (
            <option key={r} value={r}>
              {ROLE_LABEL[r]}
            </option>
          ))}
        </select>
        <button type="button" disabled={busy} onClick={invite}>
          Crear enlace de invitacion
        </button>
      </div>
      {link && (
        <div className="notice">
          Pasale este enlace a la persona (sirve una vez y caduca en 7 dias; no se vuelve a mostrar):
          <pre className="cloud-pre">{link}</pre>
          <button className="link" onClick={() => navigator.clipboard?.writeText(link)}>
            Copiar
          </button>
        </div>
      )}
      {mail ? (
        <form onSubmit={inviteMany}>
          <textarea
            rows={3}
            placeholder={`Invitar por correo: pega varias direcciones (una por línea o separadas por comas) y se enviará un enlace a cada una como ${ROLE_LABEL[role].toLowerCase()}`}
            value={emails}
            onChange={(e) => setEmails(e.target.value)}
          />
          <button disabled={busy || !emails.trim()}>Enviar invitaciones</button>
        </form>
      ) : (
        <p className="muted">
          Para enviar invitaciones por correo, el administrador del panel debe configurar el correo (SMTP).
        </p>
      )}
      {sent && (
        <div className="notice">
          {sent.map((r) => (
            <div key={r.email} className={r.status === "sent" ? "" : "error"}>
              {r.status === "sent" ? "Enviada a" : "No se pudo enviar a"} <b>{r.email}</b>
              {r.message ? `: ${r.message}` : ""}
            </div>
          ))}
        </div>
      )}
      <form className="row" onSubmit={add}>
        <input
          type="email"
          placeholder="o el correo de alguien que ya tiene cuenta"
          value={email}
          onChange={(e) => setEmail(e.target.value)}
          required
        />
        <button disabled={busy}>Agregar como {ROLE_LABEL[role].toLowerCase()}</button>
      </form>

      {members === undefined && <p className="muted">Cargando...</p>}
      {members?.map((m) => (
        <div key={m.user_id} className="row between member">
          <span>
            <b>{m.email ?? m.user_id}</b> {m.owner && <span className="chip">creador</span>}
          </span>
          <span className="row">
            <select
              value={m.role}
              disabled={busy || m.owner || (m.role === "lead" && !admin)}
              onChange={(e) => guarded(() => api.changeRole(projectId, m.user_id, e.target.value as Role))}
            >
              {(["lead", ...WORKING] as Role[]).map((r) => (
                <option key={r} value={r} disabled={r === "lead" && !admin}>
                  {ROLE_LABEL[r]}
                </option>
              ))}
            </select>
            <button
              className="link"
              disabled={busy || m.owner || (m.role === "lead" && !admin)}
              onClick={() => {
                if (confirm(`Quitar a ${m.email} del proyecto? Pierde el acceso de inmediato.`))
                  guarded(() => api.removeMember(projectId, m.user_id));
              }}
            >
              Quitar
            </button>
          </span>
        </div>
      ))}

      {invites.length > 0 && <h4>Invitaciones pendientes</h4>}
      {invites.map((i) => (
        <div key={i.id} className="row between member">
          <span>
            {ROLE_LABEL[i.role]} <span className="muted">· caduca {new Date(i.expires_at).toLocaleDateString()}</span>
          </span>
          <button className="link" disabled={busy} onClick={() => guarded(() => api.revokeInvite(projectId, i.id))}>
            Revocar
          </button>
        </div>
      ))}
    </div>
  );
}
