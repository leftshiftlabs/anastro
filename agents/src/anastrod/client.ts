// Generated-type client for anastrod's cluster API; machine tools call through this (§14.9).
import createClient from "openapi-fetch";
import type { paths } from "./cluster";

export function anastrod(baseUrl: string, token?: string) {
  return createClient<paths>({
    baseUrl,
    headers: token ? { authorization: `Bearer ${token}` } : undefined,
  });
}
