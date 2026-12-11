/** Database types (OpenIDEA `bindings.ts`: `DataSource`, `DbDriver`, `DbSslMode`, `DbSsh`, …). */
import type { IpcPath } from "./core.ts";

export type DbDriver =
  | "sqlite"
  | "postgres"
  /** MySQL and MariaDB. */
  | "mysql"
  /** Microsoft SQL Server. */
  | "sqlServer"
  | "clickhouse"
  | "oracle"
  | "snowflake"
  | "jdbc";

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

export type DbExternalTunnel = {
  executable: string;
  arguments: string[];
};

export type DbSchemaSelection = {
  all?: boolean;
  names?: string[];
};

/** Schemas tab: the databases / schemas the tree shows. Names may use `*` and `?`. */
export type DbIntrospection_Serialize = {
  allDatabases: boolean;
  databases: string[];
  allSchemas: boolean;
  schemas: string[];
  schemasByDatabase?: { [key in string]: DbSchemaSelection };
  /** `pg_catalog`, `information_schema`, `mysql`…, and service databases (`rdsadmin`…). */
  showSystem: boolean;
  /** PostgreSQL template databases (`template0`, `template1`). */
  showTemplates: boolean;
  /**
   * Object filter: the tree lists only tables, views, routines and sequences matching
   * one of these patterns (`*`, `?`; separated by commas or spaces). Empty: all.
   */
  objectFilter: string;
};

export type DbIntrospection_Deserialize = {
  allDatabases?: boolean;
  databases?: string[];
  allSchemas?: boolean;
  schemas?: string[];
  schemasByDatabase?: { [key in string]: DbSchemaSelection };
  showSystem?: boolean;
  showTemplates?: boolean;
  objectFilter?: string;
};

export type DbIntrospection = DbIntrospection_Serialize | DbIntrospection_Deserialize;

/**
 * Advanced tab: a driver property. PostgreSQL: run-time parameters (and
 * `application_name`); MySQL: session variables (and `charset`, `collation`);
 * SQLite: pragmas.
 */
export type DbProperty = {
  name?: string;
  value?: string;
};

export type DbSnowflakeAuth = "keyPair" | "password" | "token" | "oAuth" | "browser";

export type DbSnowflake = {
  warehouse?: string;
  role?: string;
  auth?: DbSnowflakeAuth;
  privateKeyFile?: string;
};

export type DbDuckLakeKind = "file" | "secret";

export type DbDuckLake_Serialize = {
  kind: DbDuckLakeKind;
  value: string;
  dataPath?: string | null;
};

export type DbDuckLake_Deserialize = {
  kind: DbDuckLakeKind;
  value: string;
  dataPath?: string | null;
};

export type DbDuckLake = DbDuckLake_Serialize | DbDuckLake_Deserialize;

/** A saved data source (backend → UI shape). */
export type DataSource_Serialize = {
  id: string;
  name: string;
  driver: DbDriver;
  jdbcDriver?: string;
  host: string;
  port: number | null;
  database: string;
  user: string;
  /** SQLite database file (absolute, or relative to the project root). */
  file: IpcPath | null;
  ssl: DbSslMode;
  /** Keep the password in the saved passwords. */
  savePassword: boolean;
  /** Refuse statements other than queries (enforced by the database session where possible). */
  readOnly: boolean;
  /** SSH tunnel settings (`None`: never configured; kept but unused when not `enabled`). */
  ssh: DbSsh | null;
  externalTunnel?: DbExternalTunnel | null;
  /** Wire-compatible product preset (`cockroachdb`, `tidb`…; empty: the driver itself). */
  vendor: string;
  color: DbColor | null;
  comment: string;
  /** Connect with `url` instead of the host / port / database fields. */
  urlOnly: boolean;
  url: string;
  /** PEM files; `~/` is the home directory. */
  sslCaFile: string;
  sslCertFile: string;
  sslKeyFile: string;
  options: DbOptions;
  introspection: DbIntrospection_Serialize;
  properties: DbProperty[];
  snowflake: DbSnowflake | null;
  duckLake?: DbDuckLake_Serialize | null;
  global: boolean;
  pluginOwner?: string | null;
  pluginSourceId?: string | null;
};

/** A saved data source (UI → backend shape). Every field is optional on the wire (serde `default`). */
export type DataSource_Deserialize = {
  id?: string;
  name?: string;
  driver?: DbDriver;
  jdbcDriver?: string;
  host?: string;
  port?: number | null;
  database?: string;
  user?: string;
  file?: IpcPath | null;
  ssl?: DbSslMode;
  savePassword?: boolean;
  readOnly?: boolean;
  ssh?: DbSsh | null;
  externalTunnel?: DbExternalTunnel | null;
  vendor?: string;
  color?: DbColor | null;
  comment?: string;
  urlOnly?: boolean;
  url?: string;
  sslCaFile?: string;
  sslCertFile?: string;
  sslKeyFile?: string;
  options?: DbOptions;
  introspection?: DbIntrospection_Deserialize;
  properties?: DbProperty[];
  snowflake?: DbSnowflake | null;
  duckLake?: DbDuckLake_Deserialize | null;
  global?: boolean;
  pluginOwner?: string | null;
  pluginSourceId?: string | null;
};

export type DataSource = DataSource_Serialize | DataSource_Deserialize;
