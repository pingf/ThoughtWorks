/** Database types (OpenIDEA `bindings.ts`: `DataSource`, `DbDriver`, `DbSslMode`, `DbSsh`, …). */
import type { IpcPath } from "./core.ts";

export type DbDriver =
  | "sqlite"
  | "postgres"
  /** MySQL and MariaDB. */
  | "mysql"
  /** Microsoft SQL Server. */
  | "sqlServer";

export type DbSslMode =
  | "disable"
  | "prefer"
  | "require"
  /** Require, and check the server certificate against the CA file. */
  | "verifyCa"
  /** `verifyCa`, and check that the certificate names the host. */
  | "verifyFull";

/** IDEA's data source colours (tree node and console tab tint), e.g. red for production. */
export type DbColor = "red" | "orange" | "yellow" | "green" | "blue" | "violet";

export type DbTxMode = "auto" | "manual";

export type SshAuth =
  | "password"
  /** A private key file, optionally protected by a passphrase. */
  | "keyPair"
  /** `~/.ssh/config` (HostName, User, Port, IdentityFile, ProxyJump) and the SSH agent. */
  | "openSsh";

/** Connect through an SSH tunnel: the database host and port are reached from `host`. */
export type DbSsh = {
  enabled?: boolean;
  /** A Settings › SSH Configurations id to connect with; empty = the fields below. */
  config?: string;
  /** Host name, or a `Host` alias of `~/.ssh/config` with `openSsh` auth. */
  host?: string;
  port?: number | null;
  user?: string;
  auth?: SshAuth;
  /** Private key for `keyPair`; `~/` is the home directory. */
  keyFile?: string;
  /** Keep the SSH password / key passphrase in the saved passwords. */
  saveSecret?: boolean;
};

/** Options tab: session settings applied to every connection. */
export type DbOptions = {
  transaction?: DbTxMode;
  /** PostgreSQL `search_path` (unqualified names resolve there). */
  defaultSchema?: string;
  /** Session time zone (`TimeZone` / `time_zone`); empty keeps the default. */
  timeZone?: string;
  /** Statements run on every new connection. */
  startupScript?: string;
  /** Run `SELECT 1` this often while connected. */
  keepAliveSecs?: number | null;
  /** Disconnect after this long without statements (enforced by the UI, which sees the activity). */
  autoDisconnectSecs?: number | null;
  /** PostgreSQL: show only the configured database, its schemas right under the data source. */
  singleDatabase?: boolean;
};

/** Schemas tab: the databases / schemas the tree shows. Names may use `*` and `?`. */
export type DbIntrospection = {
  allDatabases?: boolean;
  databases?: string[];
  allSchemas?: boolean;
  schemas?: string[];
  /** `pg_catalog`, `information_schema`, `mysql`…, and service databases (`rdsadmin`…). */
  showSystem?: boolean;
  /** PostgreSQL template databases (`template0`, `template1`). */
  showTemplates?: boolean;
  /**
   * Object filter: the tree lists only tables, views, routines and sequences matching
   * one of these patterns (`*`, `?`; separated by commas or spaces). Empty: all.
   */
  objectFilter?: string;
};

/**
 * Advanced tab: a driver property. PostgreSQL: run-time parameters (and
 * `application_name`); MySQL: session variables (and `charset`, `collation`);
 * SQLite: pragmas.
 */
export type DbProperty = {
  name?: string;
  value?: string;
};

/** A saved data source. Every field is optional on the wire (serde `default`). */
export type DataSource = {
  id?: string;
  name?: string;
  driver?: DbDriver;
  host?: string;
  port?: number | null;
  database?: string;
  user?: string;
  /** SQLite database file (absolute, or relative to the project root). */
  file?: IpcPath | null;
  ssl?: DbSslMode;
  /** Keep the password in the saved passwords. */
  savePassword?: boolean;
  /** Refuse statements other than queries (enforced by the database session where possible). */
  readOnly?: boolean;
  /** SSH tunnel settings (`None`: never configured; kept but unused when not `enabled`). */
  ssh?: DbSsh | null;
  /** Wire-compatible product preset (`cockroachdb`, `tidb`…; empty: the driver itself). */
  vendor?: string;
  color?: DbColor | null;
  comment?: string;
  /** Connect with `url` instead of the host / port / database fields. */
  urlOnly?: boolean;
  url?: string;
  /** PEM files; `~/` is the home directory. */
  sslCaFile?: string;
  sslCertFile?: string;
  sslKeyFile?: string;
  options?: DbOptions;
  introspection?: DbIntrospection;
  properties?: DbProperty[];
};
