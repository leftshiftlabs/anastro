import { useMutation, useQuery, useQueryClient } from "@tanstack/react-query";
import { api, call, errorMessage } from "@/api/client";
import { whoamiQuery } from "@/api/queries";
import type { ClusterRole, ClusterUser } from "@/api/types";
import { Choice } from "@/components/page";
import { SettingsSection } from "@/components/settings-layout";
import { Badge } from "@/components/ui/badge";
import { Button } from "@/components/ui/button";
import { Rows } from "@/components/ui/skeleton";
import { Table, TableBody, TableCell, TableHead, TableHeader, TableRow } from "@/components/ui/table";
import { ago } from "@/lib/format";
import { useClusterAccess } from "./operations";

type Role = ClusterRole | "none";

const ROLES = [
  ["none", "No cluster role"],
  ["cluster:viewer", "Viewer"],
  ["cluster:operator", "Operator"],
  ["cluster:admin", "Admin"],
] as const satisfies readonly (readonly [Role, string])[];

const usersQuery = ["cluster", "users"] as const;

/** Ops → Users (§18.1): everyone in the cluster, for cluster admins to disable, enable and give cluster roles. */
export function Users() {
  const { admin } = useClusterAccess();
  const users = useQuery({ queryKey: usersQuery, queryFn: () => call(api.GET("/v1/cluster/users")), enabled: admin });
  if (!admin) return <p className="text-sm text-muted-foreground">Users needs the cluster:admin role.</p>;
  return (
    <SettingsSection
      title="Users"
      description="A disabled user keeps their history, but none of their devices or API keys signs in, and their threads pause. The cluster always keeps one enabled admin."
      variant="plain"
    >
      {users.isPending ? (
        <Rows />
      ) : users.isError ? (
        <p role="alert" className="p-4 text-sm text-destructive">{errorMessage(users.error)}</p>
      ) : (
        <Table>
          <TableHeader>
            <TableRow>
              <TableHead>Name</TableHead>
              <TableHead>Email</TableHead>
              <TableHead>Cluster role</TableHead>
              <TableHead>Status</TableHead>
              <TableHead>Joined</TableHead>
              <TableHead />
            </TableRow>
          </TableHeader>
          <TableBody>
            {users.data.map((u) => (
              <UserRow key={u.id} user={u} />
            ))}
          </TableBody>
        </Table>
      )}
    </SettingsSection>
  );
}

function UserRow({ user: u }: { user: ClusterUser }) {
  const me = useQuery(whoamiQuery).data;
  const you = me?.kind === "user" && me.id === u.id;
  const client = useQueryClient();
  const params = { path: { user: u.id } };
  const change = useMutation({
    mutationFn: (to: { disabled: boolean } | { role: Role }) =>
      "role" in to
        ? call(api.PUT("/v1/cluster/users/{user}/cluster-role", { params, body: { cluster_role: to.role === "none" ? null : to.role } }))
        : to.disabled
          ? call(api.POST("/v1/cluster/users/{user}/disable", { params }))
          : call(api.POST("/v1/cluster/users/{user}/enable", { params })),
    onSuccess: () => Promise.all([client.invalidateQueries({ queryKey: usersQuery }), you && client.invalidateQueries({ queryKey: whoamiQuery.queryKey })]),
  });
  const disabled = !!u.disabled_at;
  return (
    <TableRow data-testid={`user-${u.name}`}>
      <TableCell className="font-medium">
        {u.name}
        {you && <Badge variant="outline" className="ms-1">you</Badge>}
      </TableCell>
      <TableCell>{u.email ?? "—"}</TableCell>
      <TableCell>
        <Choice<Role>
          label={`Cluster role of ${u.name}`}
          value={(u.cluster_role as Role | null | undefined) ?? "none"}
          options={ROLES}
          disabled={change.isPending}
          onChange={(role) => change.mutate({ role })}
        />
      </TableCell>
      <TableCell>
        <Badge variant={disabled ? "warning" : "success"}>{disabled ? "Disabled" : "Enabled"}</Badge>
      </TableCell>
      <TableCell title={u.created_at} className="whitespace-nowrap">{ago(u.created_at)}</TableCell>
      <TableCell>
        {!you && (
          <Button size="sm" variant="ghost" disabled={change.isPending} onClick={() => change.mutate({ disabled: !disabled })}>
            {disabled ? "Enable" : "Disable"}
          </Button>
        )}
        {change.isError && <p role="alert" className="text-xs text-destructive">{errorMessage(change.error)}</p>}
      </TableCell>
    </TableRow>
  );
}
