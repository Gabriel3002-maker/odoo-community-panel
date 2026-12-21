import { useCallback, useEffect, useState } from "react";
import { api, Environment, SshAccess } from "./api";

interface Props {
  env: Environment;
  onError: (err: unknown) => void;
}

/** OpenSSH rejects a key file whose last line has no line break. */
const keyText = (key: string) => (key.endsWith("\n") ? key : `${key}\n`);

function download(name: string, text: string) {
  const url = URL.createObjectURL(new Blob([text], { type: "text/plain" }));
  const a = document.createElement("a");
  a.href = url;
  a.download = name;
  a.click();
  URL.revokeObjectURL(url);
}

/** A key and a list of addresses that let developers reach this environment's container over SSH. */
export default function SshAccessCard({ env, onError }: Props) {
  const [info, setInfo] = useState<SshAccess | null>(null);
  const [ips, setIps] = useState("");
  const [dirty, setDirty] = useState(false);
  const [busy, setBusy] = useState(false);
  // The private key is shown once, right after it is made; it is not kept anywhere else.
  const [secret, setSecret] = useState<string | null>(null);
  const [copied, setCopied] = useState(false);

  const load = useCallback(async () => {
    try {
      const data = await api.ssh(env.id);
      setInfo(data);
      setIps(data.allowed_ips);
      setDirty(false);
    } catch (err) {
      onError(err);
    }
  }, [env.id, onError]);

  useEffect(() => {
    setSecret(null);
    load();
  }, [load]);

  const run = async (work: () => Promise<void>) => {
    setBusy(true);
    try {
      await work();
    } catch (err) {
      onError(err);
    } finally {
      setBusy(false);
    }
  };

  if (!info) return <p className="muted">Cargando...</p>;
  if (!info.enabled) {
    return <p className="muted">Este panel no tiene activado el acceso SSH a los contenedores.</p>;
  }

  const keyFile = `${env.name}_key`;
  const connect = `ssh -i ${keyFile} -p ${info.port} ${info.user}@${info.host}`;
  const copy = `scp -s -i ${keyFile} -P ${info.port} archivo.py ${info.user}@${info.host}:`;
  const sftp = `sftp -i ${keyFile} -P ${info.port} ${info.user}@${info.host}`;
  const noIps = info.allowed_ips.trim() === "";

  return (
    <section className="card ssh">
      <h3>Acceso SSH al contenedor</h3>
      <p className="muted">
        Entras al contenedor de este entorno, no al servidor. Dentro eres el usuario <code>odoo</code>, con la carpeta de
        modulos y la base de datos a mano, igual que en la terminal del panel. No se permite reenviar puertos.
      </p>

      <h4>1. Direcciones que pueden conectarse</h4>
      <textarea
        rows={4}
        value={ips}
        placeholder={"203.0.113.7\n198.51.100.0/24"}
        onChange={(e) => {
          setIps(e.target.value);
          setDirty(true);
        }}
      />
      <p className="muted">
        Una por linea (o separadas por comas). Se aceptan rangos desde /16 (IPv4) o /48 (IPv6). Con la lista vacia nadie
        entra, aunque tenga la clave.
      </p>
      <button
        disabled={busy || !dirty}
        onClick={() =>
          run(async () => {
            const data = await api.setSshIps(env.id, ips);
            setInfo(data);
            setIps(data.allowed_ips);
            setDirty(false);
          })
        }
      >
        Guardar direcciones
      </button>

      <h4>2. Clave</h4>
      {info.configured ? (
        <p>
          Clave activa: <code>{info.fingerprint}</code>
        </p>
      ) : (
        <p className="muted">Todavia no hay clave. Nadie puede entrar hasta que la crees.</p>
      )}
      <p className="muted">
        La clave es una sola para todo el equipo de este entorno, asi que no se sabe quien de ellos entro. Si alguien se
        va, cambiala: la anterior deja de valer para todos al instante y hay que repartir la nueva.
      </p>
      <div className="row">
        <button
          disabled={busy}
          onClick={() => {
            if (info.configured && !window.confirm("La clave actual dejara de valer para todos. Continuar?")) return;
            run(async () => {
              const data = await api.makeSshKey(env.id);
              setSecret(data.private_key);
              setCopied(false);
              setInfo(data);
            });
          }}
        >
          {info.configured ? "Cambiar la clave" : "Crear la clave"}
        </button>
        {info.configured && (
          <button
            className="danger"
            disabled={busy}
            onClick={() => {
              if (!window.confirm("Se desactiva el acceso SSH y se cierran las conexiones abiertas. Continuar?")) return;
              run(async () => {
                setInfo(await api.disableSsh(env.id));
                setSecret(null);
              });
            }}
          >
            Desactivar el acceso
          </button>
        )}
      </div>

      {secret && (
        <div className="secret">
          <p>
            <strong>Esta es la clave privada. Solo se muestra ahora:</strong> guardala en un archivo y no la compartas por
            canales abiertos.
          </p>
          <textarea readOnly rows={8} value={secret} onFocus={(e) => e.currentTarget.select()} />
          <div className="row">
            <button
              onClick={async () => {
                await navigator.clipboard.writeText(keyText(secret));
                setCopied(true);
              }}
            >
              {copied ? "Copiada" : "Copiar"}
            </button>
            <button onClick={() => download(keyFile, keyText(secret))}>Descargar como {keyFile}</button>
          </div>
          <p className="muted">
            En tu equipo: <code>chmod 600 {keyFile}</code>
          </p>
        </div>
      )}

      {info.configured && (
        <>
          <h4>3. Conectar</h4>
          {noIps && <p className="warn">La lista de direcciones esta vacia: nadie puede conectarse todavia.</p>}
          <p className="muted">Terminal y comandos:</p>
          <pre>{connect}</pre>
          <p className="muted">Copiar archivos a la carpeta de modulos (sobre SFTP):</p>
          <pre>{`${sftp}\n${copy}`}</pre>
          <p className="muted">
            Cada conexion queda en la actividad del proyecto, con su direccion y la huella de la clave. El entorno tiene que
            estar encendido.
          </p>
        </>
      )}
    </section>
  );
}
