import { FormEvent, useEffect, useState } from "react";
import { api, getToken, setToken } from "./api";
import { ROLE_LABEL, Role } from "./access";
import Icon from "./icons";

interface Props {
  token: string;
  /** The page goes back to the panel, with this person signed in. */
  onDone: () => void;
}

/** What opens when someone follows an invitation link. */
export default function JoinPage({ token, onDone }: Props) {
  const [offer, setOffer] = useState<{ project: string; role: Role } | null | undefined>(undefined);
  const [email, setEmail] = useState("");
  const [password, setPassword] = useState("");
  const [error, setError] = useState("");
  const [busy, setBusy] = useState(false);
  const signedIn = !!getToken();

  useEffect(() => {
    api
      .invite(token)
      .then(setOffer)
      .catch((e) => {
        setOffer(null);
        setError((e as Error).message);
      });
  }, [token]);

  const run = async (fn: () => Promise<{ token?: string }>) => {
    setBusy(true);
    setError("");
    try {
      const r = await fn();
      if (r.token) setToken(r.token);
      onDone();
    } catch (err) {
      setError((err as Error).message);
    } finally {
      setBusy(false);
    }
  };

  const create = (e: FormEvent) => {
    e.preventDefault();
    run(() => api.joinWithAccount(token, email, password));
  };

  return (
    <div className="center login">
      <form className="card auth" onSubmit={create}>
        <span className="logo">
          <Icon name="box" size={28} />
        </span>
        <h1>Invitacion</h1>
        {offer === undefined && <p className="muted">Comprobando el enlace...</p>}
        {offer && (
          <p className="muted">
            Te invitaron al proyecto <b>{offer.project}</b> como {ROLE_LABEL[offer.role].toLowerCase()}.
          </p>
        )}
        {error && <p className="error">{error}</p>}
        {offer && signedIn && (
          <button type="button" disabled={busy} onClick={() => run(async () => ({ ...(await api.acceptInvite(token)), token: undefined }))}>
            Unirme con mi cuenta
          </button>
        )}
        {offer && (
          <>
            <p className="muted">{signedIn ? "O crea una cuenta nueva:" : "Crea tu cuenta:"}</p>
            <input type="email" placeholder="Email" value={email} onChange={(e) => setEmail(e.target.value)} required />
            <input
              type="password"
              placeholder="Password (min. 8 caracteres)"
              value={password}
              onChange={(e) => setPassword(e.target.value)}
              minLength={8}
              required
            />
            <button disabled={busy}>Crear cuenta y entrar</button>
          </>
        )}
        <button type="button" className="link" onClick={onDone}>
          Ir al panel
        </button>
      </form>
    </div>
  );
}
