import { useQueryClient } from "@tanstack/react-query";
import { Smartphone } from "lucide-react";
import { useEffect, useRef, useState } from "react";
import {
  AccountChangedError,
  api,
  assertSensitiveStateLease,
  callWithSensitiveStateLease,
  errorMessage,
  isStepUp,
  runWithSensitiveStateLease,
  waitWithSensitiveStateLease,
} from "@/api/client";
import { sensitiveStateLease } from "@/lib/account-generation";
import { enrollLink, newDeviceKey, qrPath, reachableNodes } from "@/lib/phone-link";
import { Button } from "./ui/button";
import { Dialog, DialogDescription, DialogFooter, DialogHeader, DialogPopup, DialogTitle } from "./ui/dialog";
import { Spinner } from "./ui/spinner";
import { showCopiedNotice } from "./ui/toast";

type State =
  | { step: "making" }
  | { step: "ready"; link: string; lease: number; flow: number }
  | { step: "failed"; message: string };

class PairingAbandonedError extends Error {}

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
  const mounted = useRef(false);
  const activeFlow = useRef(0);

  useEffect(() => {
    mounted.current = true;
    return () => {
      mounted.current = false;
      activeFlow.current++;
    };
  }, []);

  const start = async () => {
    const lease = sensitiveStateLease();
    const flow = ++activeFlow.current;
    const current = () => {
      assertSensitiveStateLease(lease);
      if (!mounted.current || activeFlow.current !== flow) throw new PairingAbandonedError();
    };
    setState({ step: "making" });
    setOpen(true);
    const result = await runWithSensitiveStateLease(lease, async () => {
      if (!crypto.subtle) throw new Error("this browser can't make keys here (it needs HTTPS or localhost)");
      const key = await waitWithSensitiveStateLease(lease, () => newDeviceKey());
      const name = "Anastro app";
      const enrolled = await key.commit(({ endpointId }) => {
        current();
        return callWithSensitiveStateLease(lease, () =>
          api.POST("/v1/auth/devices", { body: { endpoint_id: endpointId, name, pairing: true } }),
        );
      });
      const nodes = await enrolled.commit((value) => {
        current();
        return waitWithSensitiveStateLease(lease, () => reachableNodes(value.nodes));
      });
      return nodes.commit((value) => {
        current();
        if (!value.some((node) => node.relay)) throw new Error("the cluster's nodes name no relay for a phone to reach them by");
        current();
        const link = key.commit(({ seed }) => {
          current();
          const valueLink = enrollLink(seed, "cluster", value);
          current();
          return valueLink;
        });
        current();
        void qc.invalidateQueries({ queryKey: ["devices"] });
        current();
        return link;
      });
    });
    try {
      result.commit((link) => {
        current();
        setState({ step: "ready", link, lease, flow });
      });
    } catch (e) {
      if (e instanceof AccountChangedError || e instanceof PairingAbandonedError) return;
      try {
        current();
      } catch (stale) {
        if (stale instanceof AccountChangedError || stale instanceof PairingAbandonedError) return;
        throw stale;
      }
      // A stale sign-in: the step-up prompt asks, then the button again.
      if (isStepUp(e)) setOpen(false);
      else setState({ step: "failed", message: errorMessage(e) });
    }
  };

  const copy = async (ready: Extract<State, { step: "ready" }>) => {
    const current = () => {
      assertSensitiveStateLease(ready.lease);
      if (!mounted.current || activeFlow.current !== ready.flow) throw new PairingAbandonedError();
    };
    try {
      current();
      const copied = await waitWithSensitiveStateLease(ready.lease, () => navigator.clipboard.writeText(ready.link));
      copied.commit(() => {
        current();
        showCopiedNotice("Sign-in link");
      });
    } catch (e) {
      if (e instanceof AccountChangedError || e instanceof PairingAbandonedError) return;
      throw e;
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
                  onClick={() => void copy(state)}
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
