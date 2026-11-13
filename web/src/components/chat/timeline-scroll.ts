import { useLayoutEffect, useRef, useState, type RefObject } from "react";
import type { Row } from "@/lib/turns";

const END_BAND = 40;
const ANCHOR_OFFSET = 24;
const PAGE_OVERLAP = 36;

type Position = { following: boolean; row?: string; within: number; offset: number };
const positions = new Map<string, Position>();
export type ScrollStatus = { following: boolean; atEnd: boolean; current: number | null; visible: string[] };
const initialStatus: ScrollStatus = { following: true, atEnd: true, current: null, visible: [] };

function scrollsTimeline(target: EventTarget | null, view: HTMLElement, delta: number) {
  if (!(target instanceof Element)) return false;
  for (let el: Element | null = target; el && el !== view; el = el.parentElement) {
    const style = getComputedStyle(el);
    if (style.overflowY !== "auto" && style.overflowY !== "scroll") continue;
    const canScroll = delta < 0 ? el.scrollTop > 0 : el.scrollTop < el.scrollHeight - el.clientHeight;
    if (canScroll || ["contain", "none"].includes(style.overscrollBehaviorY)) return false;
  }
  return true;
}

/** Owns motion and follow intent independently of React renders and browser layout shifts. */
export function createTimelineScroll(
  view: HTMLElement,
  content: HTMLElement,
  spacer: HTMLElement,
  notify: (status: ScrollStatus) => void,
  positionKey?: string,
) {
  const saved = positionKey ? positions.get(positionKey) : undefined;
  const motionPreference = window.matchMedia?.("(prefers-reduced-motion: reduce)");
  const reducedMotion = () => motionPreference?.matches ?? false;
  let following = saved?.following ?? true;
  let leftEnd = !following;
  let reading = saved;
  let rows: Row[] = [];
  let nodes: HTMLElement[] = [];
  let nodeById = new Map<string, HTMLElement>();
  let users: HTMLElement[] = [];
  let lastUser: Extract<Row, { kind: "user" }> | undefined;
  let anchor: string | null = null;
  let sent = false;
  let space = 0;
  let opened = false;
  let previousTop = view.scrollTop;
  let previousHeight = view.scrollHeight;
  let layoutHeight = view.scrollHeight;
  let layoutWidth = content.clientWidth;
  let layoutViewport = view.clientHeight;
  let writtenTop = view.scrollTop;
  let refreshFrame: number | null = null;
  let motionFrame: number | null = null;
  let motion: { kind: "follow" | "jump" | "wheel"; target: number; from: number; start: number; last: number } | null = null;
  const maxTop = () => Math.max(0, view.scrollHeight - view.clientHeight);
  const contentHeight = () => content.getBoundingClientRect().height || view.scrollHeight - space;
  const distance = () => maxTop() - view.scrollTop;
  const rowNode = (id: string) => nodeById.get(id);
  const write = (top: number) => {
    view.scrollTop = top;
    writtenTop = view.scrollTop;
  };
  const remember = () => {
    const top = view.getBoundingClientRect().top;
    const row = nodes.find((el) => el.getBoundingClientRect().bottom > top);
    reading = { following, row: row?.dataset.rowId, within: row ? top - row.getBoundingClientRect().top : 0, offset: view.scrollTop };
    if (positionKey) positions.set(positionKey, reading);
  };
  const refresh = () => {
    if (refreshFrame !== null) cancelAnimationFrame(refreshFrame);
    refreshFrame = null;
    const { top, bottom } = view.getBoundingClientRect();
    const atEnd = distance() <= 1;
    const visible: string[] = [];
    let preceding: number | null = null;
    let firstVisible: number | null = null;
    users.forEach((node, index) => {
      const box = node.getBoundingClientRect();
      if (box.top <= top) preceding = index;
      if (box.top < bottom && box.bottom > top) {
        visible.push(node.dataset.rowId!);
        firstVisible ??= index;
      }
    });
    const current = atEnd && users.length ? users.length - 1 : firstVisible ?? preceding ?? (users.length ? 0 : null);
    if (atEnd && users.length && !visible.includes(users.at(-1)!.dataset.rowId!)) visible.push(users.at(-1)!.dataset.rowId!);
    notify({ following, atEnd, current, visible });
    remember();
  };
  const scheduleRefresh = () => {
    refreshFrame ??= requestAnimationFrame(refresh);
  };
  const stop = () => {
    if (motionFrame !== null) cancelAnimationFrame(motionFrame);
    motionFrame = null;
    motion = null;
  };
  const animate = (target: number, kind: NonNullable<typeof motion>["kind"]) => {
    if (kind === "follow" && motion?.kind === "follow") return;
    stop();
    target = Math.max(0, Math.min(maxTop(), target));
    if (reducedMotion()) {
      write(Math.max(0, Math.min(maxTop(), target)));
      refresh();
      return;
    }
    motion = { kind, target, from: view.scrollTop, start: performance.now(), last: performance.now() };
    const step = (time: number) => {
      motionFrame = null;
      if (!motion) return;
      const goal = motion.kind === "follow" ? maxTop() : Math.max(0, Math.min(maxTop(), motion.target));
      const progress = Math.min(1, Math.max(0, (time - motion.start) / (motion.kind === "wheel" ? 150 : 220)));
      const next = motion.kind === "follow"
        ? view.scrollTop + (goal - view.scrollTop) * (1 - Math.exp(-Math.max(1, time - motion.last) / 65))
        : motion.from + (goal - motion.from) * (1 - (1 - progress) ** 3);
      motion.last = time;
      if (Math.abs(goal - next) <= 0.5 || (motion.kind !== "follow" && progress === 1)) {
        write(goal);
        motion = null;
      } else {
        write(next);
        motionFrame = requestAnimationFrame(step);
      }
      refresh();
    };
    motionFrame = requestAnimationFrame(step);
  };
  const release = () => {
    following = false;
    leftEnd = distance() > END_BAND;
    stop();
    refresh();
  };
  const restoreReading = () => {
    if (!reading) return;
    const node = reading.row ? rowNode(reading.row) : null;
    write(node ? view.scrollTop + node.getBoundingClientRect().top - view.getBoundingClientRect().top + reading.within : reading.offset);
  };
  const layout = (nextRows = rows) => {
    const changed = nextRows !== rows || contentHeight() !== layoutHeight || content.clientWidth !== layoutWidth || view.clientHeight !== layoutViewport;
    const nextUser = nextRows.findLast((row) => row.kind === "user");
    const previousId = lastUser?.id;
    const appended = opened && nextUser?.kind === "user" && nextUser.id !== previousId && (sent || nextUser.pending || (previousId && nextRows.some((row) => row.id === previousId)));
    if (appended && !nextUser.steer && (following || sent || nextUser.pending)) {
      // Match T3 Code's anchored end space: only the first prompt gets room
      // beneath it. Later turns follow the real bottom of the conversation.
      anchor = nextRows.find((row) => row.kind === "user")?.id === nextUser.id ? nextUser.id : null;
      following = true;
      sent = false;
    } else if (anchor && lastUser?.pending && nextUser?.kind === "user" && nextUser.text === lastUser.text) {
      anchor = nextUser.id;
    }
    rows = nextRows;
    lastUser = nextUser?.kind === "user" ? nextUser : undefined;
    const userIds = new Set(rows.filter((row) => row.kind === "user").map((row) => row.id));
    nodes = [...content.querySelectorAll<HTMLElement>("[data-row-id]")];
    nodeById = new Map(nodes.map((node) => [node.dataset.rowId!, node]));
    users = nodes.filter((node) => userIds.has(node.dataset.rowId!));
    const node = anchor ? rowNode(anchor) : null;
    const workAfterAnchor = anchor && rows.slice(rows.findIndex((row) => row.id === anchor) + 1).some((row) => row.kind === "work");
    if (workAfterAnchor) anchor = null;
    const baseHeight = contentHeight();
    const nextSpace = node && anchor ? Math.max(0, view.scrollTop + node.getBoundingClientRect().top - view.getBoundingClientRect().top - ANCHOR_OFFSET + view.clientHeight - baseHeight) : 0;
    const oldTop = view.scrollTop;
    space = nextSpace;
    spacer.style.height = `${space}px`;
    // Removing an anchor can clamp the browser's offset before the next motion frame.
    if (view.scrollTop !== oldTop && following) writtenTop = view.scrollTop;
    if (!opened) {
      if (following) write(view.scrollHeight);
      else restoreReading();
      opened = true;
    } else if (following) {
      if (Math.abs(maxTop() - view.scrollTop) > 0.5) animate(maxTop(), "follow");
    } else if (!motion && changed) {
      restoreReading();
    }
    layoutHeight = contentHeight();
    layoutWidth = content.clientWidth;
    layoutViewport = view.clientHeight;
    previousHeight = view.scrollHeight;
    previousTop = view.scrollTop;
    refresh();
  };
  const onScroll = () => {
    const top = view.scrollTop;
    const moved = Math.abs(top - writtenTop) > 1;
    if (moved && !motion && view.scrollHeight >= previousHeight && (top < previousTop || distance() > END_BAND)) {
      following = false;
    }
    if (!following) {
      if (distance() > END_BAND) leftEnd = true;
      else if (leftEnd && top >= previousTop) {
        following = true;
        leftEnd = false;
      }
    }
    previousTop = top;
    previousHeight = view.scrollHeight;
    remember();
    scheduleRefresh();
  };
  const onWheel = (event: WheelEvent) => {
    if (event.ctrlKey || !event.deltaY || !scrollsTimeline(event.target, view, event.deltaY)) return;
    if (event.deltaY < 0 && maxTop() > 0) release();
    else if (!following) stop();
  };
  const onPointer = (event: PointerEvent) => {
    if (event.target === view || !following || distance() > END_BAND) release();
    else if (motion?.kind !== "follow") stop();
  };
  let touchY: number | undefined;
  const onTouchStart = (event: TouchEvent) => { touchY = event.touches[0]?.clientY; };
  const onTouchMove = (event: TouchEvent) => {
    const y = event.touches[0]?.clientY;
    if (y !== undefined && touchY !== undefined && y > touchY && scrollsTimeline(event.target, view, -1)) release();
    touchY = y;
  };
  const page = (key: "PageUp" | "PageDown") => {
    const base = motion?.kind === "jump" ? motion.target : view.scrollTop;
    release();
    animate(base + (key === "PageUp" ? -1 : 1) * Math.max(0, view.clientHeight - PAGE_OVERLAP), "jump");
  };
  const followEnd = () => {
    stop();
    following = true;
    leftEnd = false;
    anchor = null;
    space = 0;
    spacer.style.height = "0px";
    animate(maxTop(), "follow");
    refresh();
  };
  const onKey = (event: KeyboardEvent) => {
    if (motion?.kind === "wheel") stop();
    if (event.defaultPrevented || event.altKey || event.ctrlKey || event.metaKey || event.shiftKey || event.isComposing) return;
    if (!(event.target instanceof Element) || event.target.closest("input,textarea,select,[contenteditable=true],[role=dialog],[data-testid=timeline-minimap]")) return;
    const local = view.contains(event.target);
    if (!local && (event.target !== document.body || view.closest("[data-side-chat-pane]"))) return;
    if (["PageUp", "PageDown", "Home", "End"].includes(event.key) && scrollsTimeline(local ? event.target : view, view, ["PageUp", "Home"].includes(event.key) ? -1 : 1)) {
      event.preventDefault();
      if (event.key === "End") followEnd();
      else if (event.key === "Home") { release(); animate(0, "jump"); }
      else page(event.key as "PageUp" | "PageDown");
      return;
    }
    if (["ArrowUp", "PageUp", "Home"].includes(event.key) && maxTop() > 0 && scrollsTimeline(local ? event.target : view, view, -1)) release();
    else if (["ArrowDown", "PageDown", "End", " "].includes(event.key) && !following) stop();
  };
  view.addEventListener("scroll", onScroll, { passive: true });
  view.addEventListener("wheel", onWheel, { passive: true });
  view.addEventListener("pointerdown", onPointer, { passive: true });
  view.addEventListener("touchstart", onTouchStart, { passive: true });
  view.addEventListener("touchmove", onTouchMove, { passive: true });
  document.addEventListener("keydown", onKey);
  const onDocumentPointer = () => { if (motion && motion.kind !== "follow") stop(); };
  document.addEventListener("pointerdown", onDocumentPointer);
  const onMotionPreference = () => {
    if (!reducedMotion() || !motion) return;
    const target = motion.kind === "follow" ? maxTop() : Math.max(0, Math.min(maxTop(), motion.target));
    stop();
    write(target);
    refresh();
  };
  motionPreference?.addEventListener?.("change", onMotionPreference);
  const observer = typeof ResizeObserver === "undefined" ? null : new ResizeObserver(() => layout());
  observer?.observe(content);
  observer?.observe(view);
  return {
    layout,
    release,
    sent: () => { sent = true; },
    page,
    select: (id: string) => {
      const node = rowNode(id);
      if (!node) return;
      release();
      animate(view.scrollTop + node.getBoundingClientRect().top - view.getBoundingClientRect().top - ANCHOR_OFFSET, "jump");
    },
    followEnd,
    wheel: (event: WheelEvent) => {
      if (event.defaultPrevented || event.ctrlKey || !event.deltaY) return;
      event.preventDefault();
      const pendingTarget = motion?.kind === "wheel" ? motion.target : view.scrollTop;
      const forwarded = new WheelEvent("wheel", { bubbles: true, cancelable: true, deltaY: event.deltaY, deltaX: event.deltaX, deltaMode: event.deltaMode });
      if (!view.dispatchEvent(forwarded)) return;
      const unit = event.deltaMode === 1 ? 16 : event.deltaMode === 2 ? view.clientHeight : 1;
      const wheelDelta = (event as WheelEvent & { wheelDeltaY?: number }).wheelDeltaY;
      const precise = event.deltaMode === 0 && (wheelDelta === undefined || [1, 3].some((ratio) => Math.abs(wheelDelta + ratio * event.deltaY) < 1));
      const delta = event.deltaY * unit;
      if (precise || reducedMotion()) {
        stop();
        view.scrollBy({ top: delta, behavior: "instant" });
        remember();
        scheduleRefresh();
      } else {
        animate(pendingTarget + delta, "wheel");
      }
    },
    dispose: () => {
      remember();
      stop();
      if (refreshFrame !== null) cancelAnimationFrame(refreshFrame);
      observer?.disconnect();
      view.removeEventListener("scroll", onScroll);
      view.removeEventListener("wheel", onWheel);
      view.removeEventListener("pointerdown", onPointer);
      view.removeEventListener("touchstart", onTouchStart);
      view.removeEventListener("touchmove", onTouchMove);
      document.removeEventListener("keydown", onKey);
      document.removeEventListener("pointerdown", onDocumentPointer);
      motionPreference?.removeEventListener?.("change", onMotionPreference);
    },
  };
}

export function useTimelineScroll(
  scroller: RefObject<HTMLDivElement | null>,
  content: RefObject<HTMLDivElement | null>,
  spacer: RefObject<HTMLDivElement | null>,
  rows: Row[],
  positionKey?: string,
) {
  const controller = useRef<ReturnType<typeof createTimelineScroll> | null>(null);
  const [status, setStatus] = useState(initialStatus);
  useLayoutEffect(() => {
    if (!scroller.current || !content.current || !spacer.current) return;
    const scroll = createTimelineScroll(scroller.current, content.current, spacer.current, (next) => {
      setStatus((old) => old.following === next.following && old.atEnd === next.atEnd && old.current === next.current && old.visible.join("\n") === next.visible.join("\n") ? old : next);
    }, positionKey);
    controller.current = scroll;
    return () => {
      scroll.dispose();
      controller.current = null;
    };
  }, [scroller, content, spacer, positionKey]);
  useLayoutEffect(() => { controller.current?.layout(rows); });
  return { controller, ...status };
}
