/**
 * Store state for the Built-in DuckDB Inspector dialog (Cmd+Shift+D / Ctrl+Shift+D).
 */
import { create } from "zustand";

export type StoreInspectorTab = "data" | "schema" | "sql" | "diagnostics";

interface StoreInspectorState {
  open: boolean;
  initialDb: string | null;
  initialTable: string | null;
  initialTab: StoreInspectorTab | null;
}

export const useStoreInspector = create<StoreInspectorState>(() => ({
  open: false,
  initialDb: null,
  initialTable: null,
  initialTab: null,
}));

export function openStoreInspector(opts?: {
  db?: string;
  table?: string;
  tab?: StoreInspectorTab;
}): void {
  useStoreInspector.setState({
    open: true,
    initialDb: opts?.db ?? null,
    initialTable: opts?.table ?? null,
    initialTab: opts?.tab ?? null,
  });
}

export function closeStoreInspector(): void {
  useStoreInspector.setState({ open: false });
}

export function toggleStoreInspector(): void {
  useStoreInspector.setState((s) => ({ open: !s.open }));
}
