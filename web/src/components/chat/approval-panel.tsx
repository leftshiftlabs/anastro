// T3 Code's pending approval in the composer (MIT; see THIRD_PARTY_NOTICES.md):
// ComposerPendingApprovalPanel and ComposerPendingApprovalActions, for
// supervised mode's pauses (§15.3).
import { EllipsisIcon, ShieldIcon } from "lucide-react";
import type { Approval } from "@/api/types";
import { mcpTool } from "@/lib/mcp";
import { useTypingGuard } from "@/lib/typing-guard";
import { Button } from "../ui/button";
import { Menu, MenuItem, MenuPopup, MenuTrigger } from "../ui/menu";
import { ComposerBanner } from "./composer-banner";

export type Decide = (approval: Approval, decision: "approve" | "deny", remember: boolean) => void;

/** What kind of request it is, and what its detail is, for people and screen readers. */
export function approvalKind(tool: string): { label: string; detail: string } {
  if (tool === "bash") return { label: "Command approval", detail: "Command" };
  if (tool.startsWith("machine_")) return { label: "Machine change approval", detail: "Machine change" };
  if (mcpTool(tool)) return { label: "MCP tool approval", detail: "Tool call" };
  return { label: "Tool approval", detail: "Tool call" };
}

function toolName(tool: string) {
  const mcp = mcpTool(tool);
  return mcp ? `${mcp.server} · ${mcp.tool.replace(/_/g, " ")}` : tool.replace(/_/g, " ");
}

/**
 * The oldest of the thread's pending approvals, on top of the composer: the
 * kind of request, how many wait, and what it would run, with Decline and
 * Approve, and "Always allow in this project" under ⋯.
 */
/** `from`: a sub-agent's title, when its approval is shown in its parent (T3 Code's ChildThreadApprovals). */
export function ApprovalPanel({ pending, decide, deciding, from }: { pending: Approval[]; decide: Decide; deciding?: boolean; from?: string }) {
  // One that arrives while you type waits for you to pause (T3 Code's typing guard).
  const approval = useTypingGuard(pending)[0];
  if (!approval) return null;
  const kind = approvalKind(approval.tool);
  return (
    <ComposerBanner.Attachment>
      <ComposerBanner.Root variant="warning" density="spacious">
        <ComposerBanner.Row layout="approval">
          <ComposerBanner.Icon>
            <ShieldIcon />
          </ComposerBanner.Icon>
          <ComposerBanner.Content>
            <span aria-label={kind.label} role="group" className="flex min-w-0 flex-1 flex-col items-start gap-1">
              {from && <span className="w-full min-w-0 truncate text-xs font-medium text-foreground">Approval needed from {from}</span>}
              <span className="flex w-full min-w-0 items-center gap-2 text-2xs text-muted-foreground">
                <span className="shrink-0 font-medium text-warning-foreground">{kind.label}</span>
                {approval.tool !== "bash" && <span className="min-w-0 truncate">{toolName(approval.tool)}</span>}
                {pending.length > 1 && <span className="ml-auto shrink-0 tabular-nums">1/{pending.length}</span>}
              </span>
              <code
                aria-label={kind.detail}
                tabIndex={0}
                className="block max-h-20 w-full min-w-0 overflow-auto font-mono text-xs whitespace-pre text-foreground [scrollbar-width:thin] focus-visible:ring-2 focus-visible:ring-ring/70 focus-visible:outline-none focus-visible:ring-inset"
              >
                {approval.summary || kind.label}
              </code>
            </span>
          </ComposerBanner.Content>
          <ComposerBanner.Actions>
            <Button size="xs" variant="outline" disabled={deciding} onClick={() => decide(approval, "deny", false)}>
              Decline
            </Button>
            <Button size="xs" disabled={deciding} onClick={() => decide(approval, "approve", false)}>
              Approve
            </Button>
            <Menu>
              <MenuTrigger disabled={deciding} render={<Button size="icon-xs" variant="outline" aria-label="More approval options" />}>
                <EllipsisIcon />
              </MenuTrigger>
              <MenuPopup side="top" align="end">
                <MenuItem onClick={() => decide(approval, "approve", true)}>Always allow in this project</MenuItem>
              </MenuPopup>
            </Menu>
          </ComposerBanner.Actions>
        </ComposerBanner.Row>
      </ComposerBanner.Root>
    </ComposerBanner.Attachment>
  );
}
