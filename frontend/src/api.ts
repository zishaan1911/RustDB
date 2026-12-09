import type { ApiError, ModelInfo, RunOutcome, StatementResult, TableInfo } from './types';

export class ApiFailure extends Error {
  constructor(readonly error: ApiError) {
    super(error.message);
  }
}

function headers(token: string): Record<string, string> {
  return token ? { Authorization: `Bearer ${token}` } : {};
}

function isRecord(v: unknown): v is Record<string, unknown> {
  return typeof v === 'object' && v !== null;
}

async function failure(res: Response): Promise<ApiFailure> {
  try {
    const body: unknown = await res.json();
    if (isRecord(body) && isRecord(body.error)) {
      const { code, message } = body.error;
      if (typeof code === 'string' && typeof message === 'string') {
        return new ApiFailure({ code, message });
      }
    }
  } catch {
    // fall through to a generic error
  }
  return new ApiFailure({ code: `HTTP_${res.status}`, message: res.statusText || 'request failed' });
}

async function getJson<T>(path: string, token: string): Promise<T> {
  const res = await fetch(path, { headers: headers(token) });
  if (!res.ok) throw await failure(res);
  return (await res.json()) as T;
}

export async function health(): Promise<boolean> {
  try {
    return (await fetch('/health')).ok;
  } catch {
    return false;
  }
}

export async function fetchTables(token: string): Promise<TableInfo[]> {
  return (await getJson<{ tables: TableInfo[] }>('/tables', token)).tables;
}

export async function fetchModels(token: string): Promise<ModelInfo[]> {
  return (await getJson<{ models: ModelInfo[] }>('/models', token)).models;
}

export async function runQuery(sql: string, token: string): Promise<RunOutcome> {
  const start = performance.now();
  try {
    const res = await fetch('/query', {
      method: 'POST',
      headers: { ...headers(token), 'Content-Type': 'text/plain' },
      body: sql,
    });
    if (!res.ok) throw await failure(res);
    const body = (await res.json()) as { results: StatementResult[] };
    return { ok: true, results: body.results, elapsedMs: performance.now() - start };
  } catch (e) {
    const error: ApiError =
      e instanceof ApiFailure ? e.error : { code: 'NETWORK_ERROR', message: String(e) };
    return { ok: false, error, elapsedMs: performance.now() - start };
  }
}
