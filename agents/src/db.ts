// Postgres for the sidecar: Pi Durable's storage (schema `pi`, §6.6) and the
// thread leases (§14.9). The schema itself is migrated by apid (crates/db/migrations).
import postgres from "postgres";

export type Sql = postgres.Sql<{ bigint: number }>;
export type TxSql = postgres.TransactionSql<{ bigint: number }>;
export type Executor = Sql | TxSql;

/**
 * Connect from a libpq-style URL. A `host=` query parameter naming a directory
 * is a Unix socket, as the local Postgres uses (`postgres:///anastro?host=/run/postgresql`).
 */
export function connect(url: string, options: { max?: number; password?: string } = {}): Sql {
  const parsed = new URL(url);
  const socketDir = parsed.searchParams.get("host");
  const user = parsed.searchParams.get("user") ?? (decodeURIComponent(parsed.username) || undefined);
  const database = decodeURIComponent(parsed.pathname.replace(/^\//, "")) || undefined;
  return postgres({
    ...(socketDir?.startsWith("/")
      ? { path: `${socketDir}/.s.PGSQL.${parsed.port || 5432}` }
      : { host: parsed.hostname || "localhost", port: Number(parsed.port || 5432) }),
    user,
    database,
    password: options.password ?? (decodeURIComponent(parsed.password) || undefined),
    max: options.max ?? 10,
    onnotice: () => {},
    // IDs and sequences are bigint; Pi Durable keeps them inside the safe integer range.
    types: {
      bigint: {
        to: 20,
        from: [20],
        serialize: (x: number) => String(x),
        parse: (x: string) => Number(x),
      },
    },
  }) as Sql;
}
