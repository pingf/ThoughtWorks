/**
 * Data source types for New ▸ Data Source: the drivers the backend speaks and
 * the products that speak their wire protocol (port / URL-scheme presets).
 * Same 22 entries as ThoughtWorks `features/database/vendors.ts`.
 */
import type { DataSource, DbDriver, DbSslMode } from "../types/db.ts";

export interface DbVendor {
  /** Stored in `DataSource.vendor`; a driver's own entry has the driver's id (and stores `""`). */
  readonly id: string;
  readonly label: string;
  readonly driver: DbDriver;
  /** `null` for file databases. */
  readonly defaultPort: number | null;
  /** JDBC URL scheme (`jdbc:<scheme>://…`). */
  readonly jdbcScheme: string;
  /** Managed services that only accept encrypted connections. */
  readonly ssl?: DbSslMode;
}

// id, label, driver, port, scheme, ssl — sorted by label as the menu shows them.
type Row = [id: string, label: string, driver: DbDriver, port: number | null, scheme: string, ssl?: DbSslMode];
const ROWS: readonly Row[] = [
  ["aurora-mysql", "Amazon Aurora MySQL", "mysql", 3306, "mysql"],
  ["redshift", "Amazon Redshift", "postgres", 5439, "redshift", "require"],
  ["clickhouse", "ClickHouse", "clickhouse", 8123, "clickhouse"],
  ["cockroachdb", "CockroachDB", "postgres", 26257, "postgresql"],
  ["jdbc", "Custom JDBC", "jdbc", null, ""],
  ["duckdb", "DuckDB", "jdbc", null, "duckdb"],
  ["greenplum", "Greenplum", "postgres", 5432, "postgresql"],
  ["mariadb", "MariaDB", "mysql", 3306, "mariadb"],
  ["sqlServer", "Microsoft SQL Server", "sqlServer", 1433, "sqlserver"],
  ["mysql", "MySQL", "mysql", 3306, "mysql"],
  ["neon", "Neon", "postgres", 5432, "postgresql", "require"],
  ["oceanbase", "OceanBase (MySQL mode)", "mysql", 2881, "oceanbase"],
  ["oracle", "Oracle", "oracle", 1521, "oracle"],
  ["postgres", "PostgreSQL", "postgres", 5432, "postgresql"],
  ["singlestore", "SingleStore", "mysql", 3306, "singlestore"],
  ["snowflake", "Snowflake", "snowflake", 443, "snowflake"],
  ["sqlite", "SQLite", "sqlite", null, "sqlite"],
  ["starrocks", "StarRocks", "mysql", 9030, "starrocks"],
  ["supabase", "Supabase", "postgres", 5432, "postgresql", "require"],
  ["tidb", "TiDB", "mysql", 4000, "mysql"],
  ["timescaledb", "TimescaleDB", "postgres", 5432, "postgresql"],
  ["yugabytedb", "YugabyteDB", "postgres", 5433, "postgresql"],
];

/** A fresh copy of the vendor table (callers may sort / filter it freely). */
export function createDbVendors(): DbVendor[] {
  return ROWS.map(([id, label, driver, defaultPort, jdbcScheme, ssl]) =>
    Object.freeze({ id, label, driver, defaultPort, jdbcScheme, ...(ssl ? { ssl } : {}) }),
  );
}

export const DB_VENDORS: readonly DbVendor[] = Object.freeze(createDbVendors());

const BY_ID: ReadonlyMap<string, DbVendor> = new Map(DB_VENDORS.map((v) => [v.id, v]));

export function vendorById(id: string): DbVendor | undefined {
  return BY_ID.get(id);
}

/** The type of a data source: its preset when it fits the driver, else the driver's own entry. */
export function vendorOf(source: Pick<DataSource, "vendor" | "driver">): DbVendor {
  const driver = source.driver ?? "sqlite";
  const preset = source.vendor ? BY_ID.get(source.vendor) : undefined;
  return preset && (preset.driver === driver || driver === "jdbc") ? preset : BY_ID.get(driver)!;
}

/** The fields a new data source of vendor `v` (or vendor id) starts with. */
export function vendorPreset(v: DbVendor | string): Partial<DataSource> {
  const vendor = typeof v === "string" ? BY_ID.get(v) : v;
  if (!vendor) throw new Error(`ide-api: unknown database vendor ${String(v)}`);
  return {
    driver: vendor.driver,
    vendor: vendor.id === vendor.driver ? "" : vendor.id,
    port: vendor.defaultPort,
    ...(vendor.ssl ? { ssl: vendor.ssl } : {}),
  };
}

/** The JDBC URL of a data source's fields (General tab preview). */
export function jdbcUrl(source: DataSource): string {
  const v = vendorOf(source);
  if (source.driver === "jdbc") return source.url ?? "";
  if (v.driver === "sqlite") return `jdbc:sqlite:${source.file ?? ""}`;
  const rawHost = source.host?.trim() || "localhost";
  const host = rawHost.includes(":") && !rawHost.startsWith("[") ? `[${rawHost}]` : rawHost;
  const port = source.port ?? v.defaultPort;
  const db = source.database ? `/${encodeURIComponent(source.database)}` : "";
  return `jdbc:${v.jdbcScheme}://${host}${port ? `:${port}` : ""}${db}`;
}
