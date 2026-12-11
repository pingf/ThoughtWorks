import { useCallback, useEffect, useRef, useState } from "react";

/** Keeps the last successful value visible; a late read cannot undo a save or newer read. */
export function useGatewayResource<T>(load: () => Promise<T>) {
  const [data, setData] = useState<T | null>(null);
  const [error, setError] = useState<unknown>(null);
  const [refreshing, setRefreshing] = useState(false);
  const [settledFor, setSettledFor] = useState<(() => Promise<T>) | null>(null);
  const sequence = useRef(0);
  const invalidate = useCallback(() => {
    sequence.current++;
  }, []);
  const fetchData = useCallback(async () => {
    const request = ++sequence.current;
    try {
      const value = await load();
      if (sequence.current === request) {
        setData(value);
        setError(null);
      }
      return value;
    } catch (e) {
      if (sequence.current === request) setError(e);
      throw e;
    } finally {
      if (sequence.current === request) {
        setRefreshing(false);
        setSettledFor(() => load);
      }
    }
  }, [load]);
  const reload = useCallback(() => {
    setRefreshing(true);
    setError(null);
    return fetchData();
  }, [fetchData]);
  useEffect(() => {
    void fetchData().catch(() => {});
    return invalidate;
  }, [fetchData, invalidate]);
  const replace = useCallback(
    (value: T | ((previous: T | null) => T | null)) => {
      invalidate();
      setData(value);
      setError(null);
      setRefreshing(false);
      setSettledFor(() => load);
    },
    [invalidate, load],
  );
  return { data, error, loading: refreshing || settledFor !== load, reload, replace };
}

export function useGatewayOperation() {
  const lock = useRef(false);
  const [pending, setPending] = useState(false);
  const [error, setError] = useState<unknown>(null);
  const run = async (operation: () => Promise<void>) => {
    if (lock.current) return;
    lock.current = true;
    setPending(true);
    setError(null);
    try {
      await operation();
    } catch (e) {
      setError(e);
    } finally {
      lock.current = false;
      setPending(false);
    }
  };
  return { pending, error, run };
}
