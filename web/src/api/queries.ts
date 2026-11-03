import { queryOptions } from "@tanstack/react-query";
import { api } from "./client";

export const healthQuery = queryOptions({
  queryKey: ["health"],
  queryFn: async () => {
    const { data, error } = await api.GET("/healthz");
    if (error) return error;
    return data;
  },
  refetchInterval: 10_000,
});

export const versionQuery = queryOptions({
  queryKey: ["version"],
  queryFn: async () => {
    const { data, error } = await api.GET("/v1/version");
    if (error) throw error;
    return data;
  },
  staleTime: Infinity,
});
