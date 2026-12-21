import { FormEvent, useState } from "react";
import { api } from "./api";
import Icon from "./icons";

/** What opens when someone follows the link from the "forgot my password" mail. */
export default function ResetPage({ token, onDone }: { token: string; onDone: () => void }) {
  const [password, setPassword] = useState("");
  const [again, setAgain] = useState("");
  const [error, setError] = useState("");
  const [changed, setChanged] = useState(false);
  const [busy, setBusy] = useState(false);

  const submit = async (e: FormEvent) => {
    e.preventDefault();
    if (password !== again) {
      setError("Las dos contraseñas no coinciden.");
      return;
    }
    setBusy(true);
    setError("");
    try {
      await api.reset(token, password);
      setChanged(true);
    } catch (err) {
      setError((err as Error).message);
    } finally {
      setBusy(false);
    }
  };

  return (
    <div className="center login">
      <form className="card auth" onSubmit={submit}>
        <span className="logo">
          <Icon name="box" size={28} />
        </span>
        <h1>Odoo Community</h1>
        {changed ? (
          <>
            <p className="muted">Listo: ya puedes entrar con tu contraseña nueva.</p>
            <button type="button" onClick={onDone}>
              Ir a iniciar sesión
            </button>
          </>
        ) : (
          <>
            <p className="muted">Elige tu contraseña nueva (entre 10 y 72 caracteres)</p>
            <input
              type="password"
              placeholder="Contraseña nueva"
              value={password}
              onChange={(e) => setPassword(e.target.value)}
              minLength={10}
              maxLength={72}
              autoComplete="new-password"
              required
            />
            <input
              type="password"
              placeholder="Repítela"
              value={again}
              onChange={(e) => setAgain(e.target.value)}
              minLength={10}
              maxLength={72}
              autoComplete="new-password"
              required
            />
            {error && <p className="error">{error}</p>}
            <button disabled={busy}>Cambiar contraseña</button>
          </>
        )}
      </form>
    </div>
  );
}
