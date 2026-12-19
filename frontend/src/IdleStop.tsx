import { useCallback, useEffect, useState } from "react";
import { api, Environment, IdleSetting } from "./api";

interface Props {
  env: Environment;
  onError: (err: unknown) => void;
}

const label = (hours: number) =>
  hours === 0 ? "Nunca" : hours === 1 ? "Despues de 1 hora" : `Despues de ${hours} horas`;

/** Development and staging switch themselves off when nobody uses them; this is how long they wait. */
export default function IdleStop({ env, onError }: Props) {
  const [setting, setSetting] = useState<IdleSetting | null>(null);
  const [busy, setBusy] = useState(false);

  const load = useCallback(async () => {
    try {
      setSetting(await api.idleStop(env.id));
    } catch (err) {
      onError(err);
    }
  }, [env.id, onError]);

  useEffect(() => {
    load();
  }, [load]);

  if (!setting?.applies) return null;

  return (
    <section className="card">
      <h3>Apagado por inactividad</h3>
      <label>
        Apagar este entorno si nadie lo usa{" "}
        <select
          value={setting.hours}
          disabled={busy}
          onChange={async (e) => {
            setBusy(true);
            try {
              await api.setIdleStop(env.id, Number(e.target.value));
              await load();
            } catch (err) {
              onError(err);
            } finally {
              setBusy(false);
            }
          }}
        >
          {setting.choices.map((h) => (
            <option key={h} value={h}>
              {label(h)}
            </option>
          ))}
        </select>
      </label>
      <p className="muted">
        Se cuenta como uso cualquier visita a su direccion, un despliegue, un build o un respaldo, y el momento en que lo
        enciendes. Al apagarse libera la memoria; se vuelve a encender con Iniciar y no se pierde nada. Produccion nunca
        se apaga sola.
      </p>
    </section>
  );
}
