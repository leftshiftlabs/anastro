// Postgres for the sidecar: Pi Durable's storage (schema `pi`, §6.6) and the
// thread leases (§14.9). The schema itself is migrated by apid (crates/db/migrations).
import postgres from "postgres";

export type Sql = postgres.Sql<{ bigint: number }>;
export type TxSql = postgres.TransactionSql<{ bigint: number }>;
export type Executor = Sql | TxSql;

/**
 * Connect from a libpq-style URL: a `host=` query parameter naming a directory is a Unix socket, as the local
 * Postgres uses (`postgres:///anastro?host=/run/postgresql`); otherwise postgres.js takes the URL as it is,
 * including several hosts and `target_session_attrs=read-write` (§6.2).
 */
export function connect(url: string, options: { max?: number; password?: string } = {}): Sql {
  const common = {
    max: options.max ?? 10,
    onnotice: () => {},
    ...(options.password !== undefined ? { password: options.password } : {}),
    // IDs and sequences are bigint; Pi Durable keeps them inside the safe integer range.
    types: {
      bigint: {
        to: 20,
        from: [20],
        serialize: (x: number) => String(x),
        parse: (x: string) => Number(x),
      },
    },
  };
  const socketDir = /[?&]host=(\/[^&]*)/.exec(url)?.[1];
  if (socketDir === undefined) {
    // postgres.js takes a hot standby for read-write (it checks only
    // `default_transaction_read_only`, which a standby reports `off`); its
    // `primary` checks `in_hot_standby`, as libpq's read-write does.
    const readWrite = /[?&]target_session_attrs=read-write(&|$)/.test(url);
    return postgres(url, { ...common, ...(readWrite ? { target_session_attrs: "primary" as const } : {}) }) as Sql;
  }
  const parsed = new URL(url);
  const user = parsed.searchParams.get("user") ?? (decodeURIComponent(parsed.username) || undefined);
  const database = decodeURIComponent(parsed.pathname.replace(/^\//, "")) || undefined;
  return postgres({
    ...common,
    path: `${decodeURIComponent(socketDir)}/.s.PGSQL.${parsed.port || 5432}`,
    user,
    database,
  }) as Sql;
}
