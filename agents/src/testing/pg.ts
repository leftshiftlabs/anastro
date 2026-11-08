// A scratch database per test file, with apid's migrations applied, as
// `#[sqlx::test]` does for the Rust tests (§16.3).
import { readdirSync, readFileSync } from "node:fs";
import { join } from "node:path";
import { connect, type Sql } from "../db";

const migrations = join(import.meta.dirname, "../../../crates/db/migrations");

export const DATABASE_URL = process.env.DATABASE_URL;

export type Scratch = { sql: Sql; url: string; drop: () => Promise<void> };

export async function scratchDatabase(): Promise<Scratch> {
  if (DATABASE_URL === undefined) throw new Error("DATABASE_URL is not set");
  const admin = connect(DATABASE_URL, { max: 1 });
  const name = `agents_test_${process.pid}_${Math.random().toString(36).slice(2, 10)}`;
  await admin.unsafe(`create database "${name}"`);
  const url = new URL(DATABASE_URL);
  url.pathname = `/${name}`;
  const sql = connect(url.toString());
  for (const file of readdirSync(migrations).filter((f) => f.endsWith(".sql")).sort()) {
    await sql.unsafe(readFileSync(join(migrations, file), "utf8"));
  }
  return {
    sql,
    url: url.toString(),
    drop: async () => {
      await sql.end({ timeout: 5 });
      await admin.unsafe(`drop database if exists "${name}" with (force)`);
      await admin.end({ timeout: 5 });
    },
  };
}
