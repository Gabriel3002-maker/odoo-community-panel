import { useState } from "react";
import { api, Storage } from "./api";
import { buildConfig, SERVICES } from "./cloudServices";

interface Props {
  projectId: string;
  storage: Storage | null;
  onChange: () => Promise<unknown>;
  onError: (err: unknown) => void;
}

const AUTHORIZE = "docker run --rm -it --net=host rclone/rclone authorize";

export default function CloudStorage({ projectId, storage, onChange, onError }: Props) {
  const [open, setOpen] = useState(false);
  const [type, setType] = useState("drive");
  const [folder, setFolder] = useState("odoo-backups");
  const [values, setValues] = useState<Record<string, string>>({});
  const [busy, setBusy] = useState(false);
  const service = SERVICES.find((s) => s.type === type)!;

  const run = async (fn: () => Promise<unknown>) => {
    setBusy(true);
    try {
      await fn();
      await onChange();
      setOpen(false);
      setValues({});
    } catch (err) {
      onError(err);
    } finally {
      setBusy(false);
    }
  };

  return (
    <div className="card">
      <div className="row between">
        <h3>Copia en la nube</h3>
        {storage ? (
          <button
            className="secondary"
            disabled={busy}
            onClick={() => {
              if (confirm("Desconectar la nube? Lo que ya se subio se queda alli.")) run(() => api.deleteStorage(projectId));
            }}
          >
            Desconectar
          </button>
        ) : (
          <button onClick={() => setOpen(!open)}>{open ? "Cancelar" : "Conectar"}</button>
        )}
      </div>
      {storage ? (
        <p className="muted">
          Conectada: <b>{SERVICES.find((s) => s.type === storage.kind)?.name ?? storage.kind}</b>, carpeta{" "}
          <b>{storage.folder}</b>. Los respaldos manuales y diarios de todos los entornos de este proyecto se suben solos.
        </p>
      ) : (
        <p className="muted">
          Si este servidor se pierde, se pierden sus respaldos. Conecta un servicio de almacenamiento para guardar una copia
          fuera.
        </p>
      )}
      {open && !storage && (
        <form
          className="cloud"
          onSubmit={(e) => {
            e.preventDefault();
            run(() => api.saveStorage(projectId, buildConfig(service, values), folder));
          }}
        >
          <label>
            Servicio
            <select
              value={type}
              onChange={(e) => {
                setType(e.target.value);
                setValues({});
              }}
            >
              {SERVICES.map((s) => (
                <option key={s.type} value={s.type}>
                  {s.name}
                </option>
              ))}
            </select>
          </label>
          <label>
            {service.folderLabel ?? "Carpeta"}
            <input required value={folder} onChange={(e) => setFolder(e.target.value)} />
          </label>

          {type === "drive" && (
            <ol className="muted">
              <li>
                En <b>console.cloud.google.com</b> activa "Google Drive API" y crea un ID de cliente OAuth de tipo "App de
                escritorio". En la pantalla de consentimiento publica la app: en modo de prueba el acceso caduca a los 7
                dias.
              </li>
              <li>
                En una terminal de Ubuntu (WSL), con tus datos:
                <pre>{`${AUTHORIZE} "drive" "CLIENT_ID" "CLIENT_SECRET"`}</pre>
              </li>
              <li>Abre el enlace que aparece, acepta, y pega abajo el texto que empieza con {"{"}.</li>
            </ol>
          )}
          {service.authorize && type !== "drive" && (
            <>
              <p className="muted">En una terminal de Ubuntu (WSL) ejecuta esto, acepta en el navegador y pega el token:</p>
              <pre>{`${AUTHORIZE} "${type}"`}</pre>
            </>
          )}
          {service.paste && (
            <>
              <p className="muted">
                {service.name} necesita mas datos que un token. En una terminal de Ubuntu (WSL) crea el remoto y pega aqui el
                bloque que muestra al final (type, token, drive_id, drive_type).
              </p>
              <pre>docker run --rm -it --net=host rclone/rclone config</pre>
            </>
          )}
          {service.help && <p className="muted">{service.help}</p>}

          {service.fields.map((f) => {
            const common = {
              required: !f.optional,
              value: values[f.key] ?? "",
              onChange: (e: { target: { value: string } }) => setValues({ ...values, [f.key]: e.target.value }),
            };
            return (
              <label key={f.key}>
                {f.label}
                {f.optional ? " (opcional)" : ""}
                {f.rows ? (
                  <textarea rows={f.rows} {...common} />
                ) : (
                  <input type={f.secret ? "password" : "text"} autoComplete={f.secret ? "new-password" : "off"} {...common} />
                )}
              </label>
            );
          })}
          <button disabled={busy}>{busy ? "Probando conexion..." : "Probar y guardar"}</button>
        </form>
      )}
    </div>
  );
}
