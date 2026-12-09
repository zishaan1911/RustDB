export type Value = string | number | boolean | null;

export interface StatementResult {
  columns: string[];
  rows: Value[][];
  rows_affected: number;
}

export interface ColumnInfo {
  name: string;
  data_type: string;
  nullable: boolean;
}

export interface IndexInfo {
  name: string;
  column: string;
}

export interface TableInfo {
  name: string;
  columns: ColumnInfo[];
  indexes: IndexInfo[];
}

export interface ModelInfo {
  name: string;
  algorithm: string;
  table: string;
  features: string[];
  target: string | null;
  rows: number;
  metrics: Record<string, number>;
}

export interface ApiError {
  code: string;
  message: string;
}

export type RunOutcome =
  | { ok: true; results: StatementResult[]; elapsedMs: number }
  | { ok: false; error: ApiError; elapsedMs: number };
