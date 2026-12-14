import { useEffect, useRef, useState } from "react";
import { Terminal } from "@xterm/xterm";
import { FitAddon } from "@xterm/addon-fit";
import "@xterm/xterm/css/xterm.css";
import { api, Environment } from "./api";

export default function Shell({ env }: { env: Environment }) {
  const box = useRef<HTMLDivElement>(null);
  const [session, setSession] = useState(0);
  const [closed, setClosed] = useState(false);

  useEffect(() => {
    const term = new Terminal({ cursorBlink: true, fontSize: 13, theme: { background: "#1e1e1e" } });
    const fit = new FitAddon();
    term.loadAddon(fit);
    term.open(box.current!);
    fit.fit();
    setClosed(false);

    let ws: WebSocket | undefined;
    let gone = false;
    const send = (msg: object) => ws?.readyState === WebSocket.OPEN && ws.send(JSON.stringify(msg));
    term.onData((i) => send({ i }));
    term.onResize(({ cols, rows }) => send({ r: [cols, rows] }));
    const resize = () => fit.fit();
    window.addEventListener("resize", resize);

    api
      .shellTicket(env.id)
      .then(({ ticket }) => {
        if (gone) return;
        const scheme = location.protocol === "https:" ? "wss" : "ws";
        ws = new WebSocket(`${scheme}://${location.host}/api/instances/${env.id}/shell/ws?ticket=${ticket}`);
        ws.binaryType = "arraybuffer";
        ws.onopen = () => {
          term.writeln("Consola del contenedor de Odoo. 'psql -d NOMBRE_BASE' abre una base.");
          term.writeln('Shell de Odoo: odoo shell -d NOMBRE_BASE --db_host "$HOST" --db_user "$USER" --db_password "$PASSWORD" --no-http');
          send({ r: [term.cols, term.rows] });
          term.focus();
        };
        ws.onmessage = (e) => term.write(new Uint8Array(e.data));
        ws.onclose = () => {
          if (!gone) setClosed(true);
        };
      })
      .catch((err) => {
        term.writeln((err as Error).message);
        setClosed(true);
      });

    return () => {
      gone = true;
      window.removeEventListener("resize", resize);
      ws?.close();
      term.dispose();
    };
  }, [env.id, session]);

  return (
    <div>
      {closed && (
        <div className="row">
          <span className="muted">Sesion cerrada.</span>
          <button onClick={() => setSession(session + 1)}>Abrir otra</button>
        </div>
      )}
      <div className="terminal" ref={box} />
    </div>
  );
}
