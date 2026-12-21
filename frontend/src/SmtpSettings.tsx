import { FormEvent, useEffect, useState } from "react";
import { api, SmtpInput } from "./api";

const PRESET: Record<SmtpInput["security"], { port: number; label: string }> = {
  starttls: { port: 587, label: "STARTTLS (puerto 587, lo habitual)" },
  tls: { port: 465, label: "SSL/TLS (puerto 465)" },
  none: { port: 25, label: "Sin cifrado (solo para un servidor local, sin contraseña)" },
};

/** For the panel's administrator: the mail server that sends invitations, resets and notices. */
export default function SmtpSettings({ onError }: { onError: (err: unknown) => void }) {
  const [form, setForm] = useState<SmtpInput>({
    host: "",
    port: 587,
    username: "",
    password: "",
    from_email: "",
    security: "starttls",
  });
  const [hasPassword, setHasPassword] = useState(false);
  const [configured, setConfigured] = useState(false);
  const [loaded, setLoaded] = useState(false);
  const [to, setTo] = useState("");
  const [note, setNote] = useState("");
  const [busy, setBusy] = useState(false);

  useEffect(() => {
    api
      .smtp()
      .then((s) => {
        setConfigured(s.configured);
        if (s.configured)
          setForm({
            host: s.host ?? "",
            port: s.port ?? 587,
            username: s.username ?? "",
            password: "",
            from_email: s.from_email ?? "",
            security: s.security ?? "starttls",
          });
        setHasPassword(!!s.has_password);
        setLoaded(true);
      })
      .catch(onError);
  }, [onError]);

  const set = <K extends keyof SmtpInput>(k: K, v: SmtpInput[K]) => setForm((f) => ({ ...f, [k]: v }));

  const run = async (fn: () => Promise<string>) => {
    setBusy(true);
    setNote("");
    try {
      setNote(await fn());
    } catch (err) {
      onError(err);
    } finally {
      setBusy(false);
    }
  };

  const save = (e: FormEvent) => {
    e.preventDefault();
    run(async () => {
      await api.saveSmtp(form);
      setConfigured(true);
      setHasPassword(form.password !== "" || hasPassword);
      set("password", "");
      return "Guardado. Envía un correo de prueba para comprobarlo.";
    });
  };

  const test = () =>
    run(async () => {
      await api.testSmtp(to.trim());
      return `Correo de prueba enviado a ${to.trim()}. Revisa tu bandeja.`;
    });

  if (!loaded) return null;
  return (
    <div className="card">
      <h3>Correo del panel (SMTP)</h3>
      <p className="muted">
        Con esto el panel envía invitaciones al equipo, enlaces para recuperar la contraseña y avisos cuando falla un
        build, un despliegue o un respaldo. {configured ? "Ya está configurado." : "Todavía no está configurado."}
      </p>
      <form onSubmit={save}>
        <div className="row">
          <input placeholder="Servidor (smtp.ejemplo.com)" value={form.host} onChange={(e) => set("host", e.target.value)} required />
          <select
            value={form.security}
            onChange={(e) => {
              const security = e.target.value as SmtpInput["security"];
              setForm((f) => ({ ...f, security, port: PRESET[security].port }));
            }}
          >
            {(Object.keys(PRESET) as SmtpInput["security"][]).map((k) => (
              <option key={k} value={k}>
                {PRESET[k].label}
              </option>
            ))}
          </select>
          <input
            type="number"
            min={1}
            max={65535}
            style={{ width: 90 }}
            value={form.port}
            onChange={(e) => set("port", Number(e.target.value))}
            required
          />
        </div>
        <div className="row">
          <input placeholder="Usuario" value={form.username} onChange={(e) => set("username", e.target.value)} autoComplete="off" />
          <input
            type="password"
            placeholder={hasPassword ? "Contraseña (déjala vacía para conservar la guardada)" : "Contraseña"}
            value={form.password}
            onChange={(e) => set("password", e.target.value)}
            autoComplete="new-password"
          />
        </div>
        <div className="row">
          <input
            type="email"
            placeholder="Correo remitente (el que aparece en el From)"
            value={form.from_email}
            onChange={(e) => set("from_email", e.target.value)}
            required
          />
          <button disabled={busy}>Guardar</button>
        </div>
      </form>
      {configured && (
        <div className="row">
          <input type="email" placeholder="Enviar prueba a..." value={to} onChange={(e) => setTo(e.target.value)} />
          <button type="button" className="secondary" disabled={busy || !to.trim()} onClick={test}>
            Enviar prueba
          </button>
        </div>
      )}
      {note && <p className="muted">{note}</p>}
    </div>
  );
}
