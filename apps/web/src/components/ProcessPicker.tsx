import { useEffect, useId, useState } from "react";
import { request } from "../api";
import type { ProcessInfo } from "../generated/management";

export default function ProcessPicker({ agent, busy, edit }: {
  agent: string; busy: boolean; edit: (path: string) => void;
}) {
  const [path, setPath] = useState("");
  const [programs, setPrograms] = useState<string[]>([]);
  const [error, setError] = useState("");
  const list = useId();
  useEffect(() => {
    const abort = new AbortController();
    const timer = setTimeout(async () => {
      try {
        const reply = await request<{ programs: ProcessInfo[] }>(agent,
          { type: "query", data: { type: "running_processes", data: { filter: path } } }, abort.signal);
        if (!abort.signal.aborted) {
          setPrograms([...new Set(reply.data.programs.map(p => p.path))]);
          setError("");
        }
      } catch {
        if (!abort.signal.aborted) { setPrograms([]); setError("无法读取进程列表，可手动输入路径。"); }
      }
    }, 200);
    return () => { clearTimeout(timer); abort.abort(); };
  }, [agent, path]);
  return <div className="toolbar">
    <label>目标主机上的可执行文件
      <input value={path} list={list} onChange={e => setPath(e.target.value)} placeholder="搜索进程或输入完整路径" />
    </label>
    <datalist id={list}>{programs.map(p => <option key={p} value={p} />)}</datalist>
    <button className="btn" disabled={busy || !path.trim()} onClick={() => edit(path.trim())}>设置出口</button>
    {error && <span role="status">{error}</span>}
  </div>;
}
