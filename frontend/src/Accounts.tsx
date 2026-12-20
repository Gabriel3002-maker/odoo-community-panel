import { useCallback, useEffect, useState } from "react";
import { Account, api } from "./api";

/** For the panel's administrator: every account, and a way to switch one off. */
export default function Accounts({ onError }: { onError: (err: unknown) => void }) {
  const [list, setList] = useState<Account[] | undefined>(undefined);
  const [busy, setBusy] = useState(false);

  const load = useCallback(async () => {
    try {
      setList(await api.accounts());
    } catch (err) {
      onError(err);
    }
  }, [onError]);

  useEffect(() => {
    load();
  }, [load]);

  const toggle = async (a: Account) => {
    if (!a.disabled && !confirm(`Desactivar la cuenta de ${a.email}? No podra entrar mas.`)) return;
    setBusy(true);
    try {
      await api.setDisabled(a.id, !a.disabled);
      await load();
    } catch (err) {
      onError(err);
    } finally {
      setBusy(false);
    }
  };

  return (
    <div className="card">
      <h3>Cuentas del panel</h3>
      <p className="muted">Una cuenta desactivada pierde el acceso en su siguiente peticion.</p>
      {list === undefined && <p className="muted">Cargando...</p>}
      {list?.map((a) => (
        <div key={a.id} className="row between member">
          <span>
            <b>{a.email}</b> {a.is_admin && <span className="chip">administrador</span>}{" "}
            {a.disabled && <span className="chip stage-production">desactivada</span>}{" "}
            <span className="muted">{a.projects} proyectos</span>
          </span>
          {!a.is_admin && (
            <button className="link" disabled={busy} onClick={() => toggle(a)}>
              {a.disabled ? "Activar" : "Desactivar"}
            </button>
          )}
        </div>
      ))}
    </div>
  );
}
