import { useState } from "react";
import { clearToken, getToken } from "./api";
import JoinPage from "./JoinPage";
import Login from "./Login";
import ProjectsPage from "./ProjectsPage";
import ProjectView from "./ProjectView";

export default function App() {
  const [authed, setAuthed] = useState(!!getToken());
  const [projectId, setProjectId] = useState<string | null>(null);
  const [invite, setInvite] = useState(() => new URLSearchParams(window.location.search).get("join"));

  const logout = () => {
    clearToken();
    setProjectId(null);
    setAuthed(false);
  };

  if (invite)
    return (
      <JoinPage
        token={invite}
        onDone={() => {
          window.history.replaceState(null, "", "/");
          setAuthed(!!getToken());
          setInvite(null);
        }}
      />
    );
  if (!authed) return <Login onAuth={() => setAuthed(true)} />;
  if (projectId) return <ProjectView projectId={projectId} onBack={() => setProjectId(null)} onLogout={logout} />;
  return <ProjectsPage onOpen={setProjectId} onLogout={logout} />;
}
