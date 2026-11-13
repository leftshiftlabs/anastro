import { MenuIcon } from "lucide-react";
import { useCompact, useNavDrawer } from "@/lib/compact";
import { cn } from "@/lib/utils";
import { Button } from "./ui/button";

/** On a phone, the start of a top bar: opens the sidebar drawer. */
export function NavToggle({ className }: { className?: string }) {
  const compact = useCompact();
  if (!compact) return null;
  return (
    <Button
      variant="ghost"
      size="icon-sm"
      aria-label="Show the sidebar"
      className={cn("-ms-2 shrink-0", className)}
      onClick={() => useNavDrawer.getState().setOpen(true)}
    >
      <MenuIcon />
    </Button>
  );
}
