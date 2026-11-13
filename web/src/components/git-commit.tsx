import { useMutation, useQueryClient } from "@tanstack/react-query";
import { useState } from "react";
import { api, call, errorMessage } from "@/api/client";
import { Button } from "./ui/button";
import { Dialog, DialogTrigger, DialogPopup, DialogTitle, DialogDescription } from "./ui/dialog";
import { Input } from "./ui/input";
import { Textarea } from "./ui/textarea";

export const shellQuote = (value: string) => "'" + value.replaceAll("'", "'\"'\"'") + "'";

/** Commit the Git index, which is separate from Anastro's filesystem snapshots. */
export function GitCommit({machine}:{machine:string}) {
  const [open,setOpen] = useState(false);
  const [cwd,setCwd] = useState("/workspace");
  const [message,setMessage] = useState("");
  const qc = useQueryClient();
  const commit = useMutation({
    mutationFn: async () => {
      const result = await call(api.POST("/v1/machines/{id}/bash",{params:{path:{id:machine}},body:{
        cmd:`cd ${shellQuote(cwd)} && git anastro-commit ${shellQuote(message)}`,commit:true,idempotency_key:crypto.randomUUID(),
      }})) as import("@/api/cluster").components["schemas"]["BashResult"];
      if (result.exit_code !== 0) throw new Error(result.output || "Git commit failed");
      return result;
    },
    onSuccess:() => {setMessage(""); void qc.invalidateQueries({queryKey:["machine",machine]});},
  });
  return <Dialog open={open} onOpenChange={setOpen}>
    <DialogTrigger render={<Button size="xs" variant="ghost" />}>Commit</DialogTrigger>
    <DialogPopup>
      <form className="flex flex-col gap-3 p-6" onSubmit={(e) => {e.preventDefault();commit.mutate();}}>
        <DialogTitle>Commit staged Git changes</DialogTitle>
        <DialogDescription>Stage files with git add first. The branch must already be pushed. This publishes a signed commit on GitHub using your linked account, or the app. The org can choose local unsigned commits instead.</DialogDescription>
        <Input aria-label="Git repository directory" disabled={commit.isPending} value={cwd} onChange={(e) => setCwd(e.target.value)} />
        <Textarea aria-label="Git commit message" disabled={commit.isPending} value={message} onChange={(e) => setMessage(e.target.value)} placeholder="Commit message" />
        <Button type="submit" disabled={commit.isPending || !message.trim() || !cwd.trim()}>{commit.isPending ? "Committing..." : "Commit staged changes"}</Button>
        {commit.isError && <p role="alert" className="text-xs text-destructive">{errorMessage(commit.error)}</p>}
        {commit.isSuccess && <pre role="status" className="overflow-auto whitespace-pre-wrap text-xs">{commit.data.output}</pre>}
      </form>
    </DialogPopup>
  </Dialog>;
}
