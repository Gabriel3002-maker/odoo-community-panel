import { FormEvent, useState } from "react";
import { api, setToken } from "./api";
import Icon from "./icons";

export default function Login({ onAuth }: { onAuth: () => void }) {
  const [mode, setMode] = useState<"login" | "register" | "forgot">("login");
  const [email, setEmail] = useState("");
  const [password, setPassword] = useState("");
  const [error, setError] = useState("");
  const [note, setNote] = useState("");
  const [busy, setBusy] = useState(false);

  const submit = async (e: FormEvent) => {
    e.preventDefault();
    setBusy(true);
    setError("");
    setNote("");
    try {
      if (mode === "forgot") {
        await api.forgot(email);
        setNote("Si esa cuenta existe, te llegará un correo con el enlace para elegir una contraseña nueva.");
        return;
      }
      const fn = mode === "login" ? api.login : api.register;
      const { token } = await fn(email, password);
      setToken(token);
      onAuth();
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
        <p className="muted">
          {mode === "login" ? "Inicia sesion" : mode === "register" ? "Crea tu cuenta" : "Recupera tu contraseña"}
        </p>
        <input
          type="email"
          placeholder="Email"
          value={email}
          onChange={(e) => setEmail(e.target.value)}
          required
        />
        {mode !== "forgot" && (
          <input
            type="password"
            placeholder="Password (min. 8 caracteres)"
            value={password}
            onChange={(e) => setPassword(e.target.value)}
            minLength={8}
            required
          />
        )}
        {error && <p className="error">{error}</p>}
        {note && <p className="muted">{note}</p>}
        <button disabled={busy}>
          {mode === "login" ? "Entrar" : mode === "register" ? "Registrarme" : "Enviarme el enlace"}
        </button>
        <button
          type="button"
          className="link"
          onClick={() => {
            setNote("");
            setError("");
            setMode(mode === "login" ? "register" : "login");
          }}
        >
          {mode === "login" ? "No tengo cuenta" : "Ya tengo cuenta"}
        </button>
        {mode === "login" && (
          <button
            type="button"
            className="link"
            onClick={() => {
              setError("");
              setMode("forgot");
            }}
          >
            Olvidé mi contraseña
          </button>
        )}
      </form>
    </div>
  );
}
