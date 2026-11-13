import { useQueryClient } from "@tanstack/react-query";
import { Smartphone } from "lucide-react";
import { useState } from "react";
import { api, callWithSensitiveStateLease, errorMessage, isStepUp, waitWithSensitiveStateLease } from "@/api/client";
import { sensitiveStateLease } from "@/lib/account-generation";
import { enrollLink, newDeviceKey, qrPath, reachableNodes } from "@/lib/phone-link";
import { Button } from "./ui/button";
import { Dialog, DialogDescription, DialogFooter, DialogHeader, DialogPopup, DialogTitle } from "./ui/dialog";
import { Spinner } from "./ui/spinner";
import { showCopiedNotice } from "./ui/toast";

type State = { step: "making" } | { step: "ready"; link: string } | { step: "failed"; message: string };

/**
 * A QR code that signs the Anastro app on a phone in as you (§15.7): a
 * pairing key made in this browser, good for ten minutes and only to swap in
 * a key the phone makes, with the nodes to reach. Scanning it with the
 * Camera opens the app with both. The desktop app takes the same link,
 * opened or pasted on its start page (§15.6).
 */
export function ConnectPhone() {
  const qc = useQueryClient();
  const [open, setOpen] = useState(false);
  const [state, setState] = useState<State>({ step: "making" });

  const start = async () => {
    const lease = sensitiveStateLease();
    setState({ step: "making" });
    setOpen(true);
    try {
      if (!crypto.subtle) throw new Error("this browser can't make keys here (it needs HTTPS or localhost)");
      const { seed, endpointId } = await waitWithSensitiveStateLease(lease, newDeviceKey());
      const name = "Anastro app";
      const enrolled = await callWithSensitiveStateLease(lease, () =>
        api.POST("/v1/auth/devices", { body: { endpoint_id: endpointId, name, pairing: true } }),
      );
      void qc.invalidateQueries({ queryKey: ["devices"] });
      const nodes = await waitWithSensitiveStateLease(lease, reachableNodes(enrolled.nodes));
      if (!nodes.some((n) => n.relay)) throw new Error("the cluster's nodes name no relay for a phone to reach them by");
      setState({ step: "ready", link: enrollLink(seed, "cluster", nodes) });
    } catch (e) {
      // A stale sign-in: the step-up prompt asks, then the button again.
      if (isStepUp(e)) setOpen(false);
      else setState({ step: "failed", message: errorMessage(e) });
    }
  };

  return (
    <>
      <Button variant="outline" size="sm" onClick={() => void start()}>
        <Smartphone /> Connect a device
      </Button>
      <Dialog open={open} onOpenChange={setOpen}>
        <DialogPopup className="max-w-sm">
          <DialogHeader>
            <DialogTitle>Connect a phone or computer</DialogTitle>
            <DialogDescription>
              Scan this with your phone's Camera, or give the link to the Anastro app on a computer. It signs the app in as you.
            </DialogDescription>
          </DialogHeader>
          <div className="flex flex-col items-center gap-3 px-6 pb-2">
            {state.step === "making" && (
              <div className="flex size-64 items-center justify-center">
                <Spinner className="size-5" />
              </div>
            )}
            {state.step === "ready" && <QrCode text={state.link} />}
            {state.step === "failed" && (
              <p role="alert" className="text-sm text-destructive-foreground">
                Couldn't make a code: {state.message}
              </p>
            )}
            {state.step === "ready" && (
              <div className="flex items-center gap-3 text-xs font-medium">
                <a href={state.link} className="text-primary underline-offset-4 hover:underline">
                  Open in the app on this device
                </a>
                <button
                  type="button"
                  className="text-primary underline-offset-4 hover:underline"
                  onClick={() => void navigator.clipboard.writeText(state.link).then(() => showCopiedNotice("Sign-in link"))}
                >
                  Copy link
                </button>
              </div>
            )}
            {state.step === "ready" && (
              <p className="text-center text-xs text-muted-foreground">
                It works once, for ten minutes: the app swaps it for a key of its own. Whoever uses it first is signed in as you, so keep it to yourself.
              </p>
            )}
          </div>
          <DialogFooter>
            <Button onClick={() => setOpen(false)}>Done</Button>
          </DialogFooter>
        </DialogPopup>
      </Dialog>
    </>
  );
}

function QrCode({ text }: { text: string }) {
  const { size, path } = qrPath(text);
  const quiet = 4;
  return (
    <svg
      role="img"
      aria-label="QR code to connect a phone or computer"
      viewBox={`${-quiet} ${-quiet} ${size + quiet * 2} ${size + quiet * 2}`}
      className="size-64 rounded-lg bg-white"
      shapeRendering="crispEdges"
    >
      <path d={path} fill="#000" />
    </svg>
  );
}
