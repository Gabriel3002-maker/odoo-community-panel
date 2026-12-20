import { FormEvent, useState } from "react";
import { api, UnauthorizedError } from "./api";

export default function ChangePassword({ onLogout }: { onLogout: () => void }) {
  const [open, setOpen] = useState(false);
  const [current, setCurrent] = useState("");
  const [next, setNext] = useState("");
  const [again, setAgain] = useState("");
  const [busy, setBusy] = useState(false);
  const [message, setMessage] = useState<{ ok: boolean; text: string } | null>(null);

  const close = () => {
    setOpen(false);
    setCurrent("");
    setNext("");
    setAgain("");
    setMessage(null);
  };

  const save = async (e: FormEvent) => {
    e.preventDefault();
    if (next !== again) {
      setMessage({ ok: false, text: "La contraseña nueva no coincide en los dos campos" });
      return;
    }
    setBusy(true);
    setMessage(null);
    try {
      await api.changePassword(current, next);
      setCurrent("");
      setNext("");
      setAgain("");
      setMessage({ ok: true, text: "Contraseña cambiada" });
    } catch (err) {
      if (err instanceof UnauthorizedError) onLogout();
      else setMessage({ ok: false, text: (err as Error).message });
    } finally {
      setBusy(false);
    }
  };

  if (!open) {
    return (
      <button className="link light" onClick={() => setOpen(true)}>
        Contraseña
      </button>
    );
  }
  return (
    <div className="modal-back" onClick={close}>
      <form className="card modal" onSubmit={save} onClick={(e) => e.stopPropagation()}>
        <h3>Cambiar contraseña</h3>
        <input
          type="password"
          placeholder="Contraseña actual"
          autoComplete="current-password"
          value={current}
          onChange={(e) => setCurrent(e.target.value)}
          required
        />
        <input
          type="password"
          placeholder="Contraseña nueva (10 caracteres o más)"
          autoComplete="new-password"
          minLength={10}
          maxLength={72}
          value={next}
          onChange={(e) => setNext(e.target.value)}
          required
        />
        <input
          type="password"
          placeholder="Repite la nueva"
          autoComplete="new-password"
          value={again}
          onChange={(e) => setAgain(e.target.value)}
          required
        />
        {message && <p className={message.ok ? "muted" : "error"}>{message.text}</p>}
        <div>
          <button type="submit" disabled={busy}>
            Cambiar
          </button>{" "}
          <button type="button" className="link" onClick={close}>
            Cerrar
          </button>
        </div>
      </form>
    </div>
  );
}
