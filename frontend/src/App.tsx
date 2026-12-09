import { useCallback, useEffect, useState } from 'react';
import { fetchModels, fetchTables, health, runQuery } from './api';
import Editor from './components/Editor';
import Header from './components/Header';
import History from './components/History';
import Results from './components/Results';
import Sidebar from './components/Sidebar';
import type { ModelInfo, RunOutcome, TableInfo } from './types';

const TOKEN_KEY = 'rustdb.token';
const HISTORY_KEY = 'rustdb.history';
const HISTORY_MAX = 50;
// Statements that change the catalog, so the sidebar must be refreshed afterwards.
const SCHEMA_CHANGE = /\b(create|drop|train\s+model)\b/i;

function load(key: string): string {
  try {
    return localStorage.getItem(key) ?? '';
  } catch {
    return '';
  }
}

function save(key: string, value: string): void {
  try {
    localStorage.setItem(key, value);
  } catch {
    // storage unavailable (private mode / quota): keep working without persistence
  }
}

function loadHistory(): string[] {
  try {
    const parsed: unknown = JSON.parse(load(HISTORY_KEY) || '[]');
    if (Array.isArray(parsed)) {
      return parsed.filter((x): x is string => typeof x === 'string').slice(0, HISTORY_MAX);
    }
  } catch {
    // corrupt history is discarded
  }
  return [];
}

export default function App() {
  const [token, setToken] = useState<string>(() => load(TOKEN_KEY));
  const [online, setOnline] = useState(false);
  const [tables, setTables] = useState<TableInfo[]>([]);
  const [models, setModels] = useState<ModelInfo[]>([]);
  const [schemaError, setSchemaError] = useState<string | null>(null);
  const [sql, setSql] = useState('SELECT 1;');
  const [running, setRunning] = useState(false);
  const [outcome, setOutcome] = useState<RunOutcome | null>(null);
  const [history, setHistory] = useState<string[]>(loadHistory);

  const refresh = useCallback(async () => {
    try {
      const [t, m] = await Promise.all([fetchTables(token), fetchModels(token)]);
      setTables(t);
      setModels(m);
      setSchemaError(null);
    } catch (e) {
      setSchemaError(e instanceof Error ? e.message : 'failed to load schema');
    }
  }, [token]);

  useEffect(() => {
    save(TOKEN_KEY, token);
    void refresh();
  }, [token, refresh]);

  useEffect(() => {
    let alive = true;
    const poll = async () => {
      const ok = await health();
      if (alive) setOnline(ok);
    };
    void poll();
    const id = setInterval(() => void poll(), 10000);
    return () => {
      alive = false;
      clearInterval(id);
    };
  }, []);

  async function run() {
    const text = sql.trim();
    if (!text || running) return;
    setRunning(true);
    const result = await runQuery(text, token);
    setOutcome(result);
    setRunning(false);
    const next = [text, ...history.filter((h) => h !== text)].slice(0, HISTORY_MAX);
    setHistory(next);
    save(HISTORY_KEY, JSON.stringify(next));
    if (SCHEMA_CHANGE.test(text)) void refresh();
  }

  return (
    <div className="flex h-screen flex-col">
      <Header online={online} token={token} onToken={setToken} />
      <div className="flex min-h-0 flex-1">
        <Sidebar
          tables={tables}
          models={models}
          error={schemaError}
          onPickTable={(name) => setSql(`SELECT * FROM ${name} LIMIT 100;`)}
        />
        <main className="flex min-w-0 flex-1 flex-col gap-4 overflow-y-auto p-4">
          <Editor sql={sql} running={running} onChange={setSql} onRun={() => void run()} />
          <Results outcome={outcome} />
          <History items={history} onPick={setSql} />
        </main>
      </div>
    </div>
  );
}
