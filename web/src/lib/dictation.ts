// Dictation in the composer (T3 Code's voice input: components/chat/
// ComposerSpeechButton.tsx and packages/client-runtime/src/voice-input, MIT):
// here through the browser's Web Speech API, so where a browser has none the
// composer offers none.
import { useEffect, useLayoutEffect, useRef, useState } from "react";
import { create } from "zustand";
import { persist } from "zustand/middleware";
import { notify } from "@/components/notices";
import { desktop } from "@/lib/desktop";

type Result = { isFinal: boolean; 0: { transcript: string } };
type Recognition = {
  lang: string;
  continuous: boolean;
  interimResults: boolean;
  onresult: ((e: { results: ArrayLike<Result> }) => void) | null;
  onerror: ((e: { error: string }) => void) | null;
  onend: (() => void) | null;
  start(): void;
  stop(): void;
  abort(): void;
};

export function speechRecognition(): (new () => Recognition) | undefined {
  if (typeof window === "undefined") return undefined;
  const w = window as unknown as { SpeechRecognition?: new () => Recognition; webkitSpeechRecognition?: new () => Recognition };
  return w.SpeechRecognition ?? w.webkitSpeechRecognition;
}

/** The language dictation listens for: empty for the browser's. */
export const useVoice = create<{ lang: string; setLang(lang: string): void }>()(
  persist((set) => ({ lang: "", setLang: (lang) => set({ lang }) }), { name: "anastro.voice" }),
);

export const DICTATION_LANGUAGES: readonly (readonly [string, string])[] = [
  ["", "Browser default"],
  ["en-US", "English (US)"],
  ["en-GB", "English (UK)"],
  ["de-DE", "Deutsch"],
  ["es-ES", "Español"],
  ["fr-FR", "Français"],
  ["it-IT", "Italiano"],
  ["pt-BR", "Português (Brasil)"],
  ["ja-JP", "日本語"],
  ["ko-KR", "한국어"],
  ["zh-CN", "中文 (简体)"],
];

/** `spoken` put into `text` over `start`..`end`, a space either side where words would run together; and the caret after it. */
export function insertDictation(text: string, start: number, end: number, spoken: string): { text: string; caret: number } {
  const before = text.slice(0, start);
  const after = text.slice(end);
  const lead = before && !/\s$/.test(before) ? " " : "";
  const trail = after && !/^\s/.test(after) ? " " : "";
  const put = `${lead}${spoken}${trail}`;
  return { text: before + put + after, caret: before.length + lead.length + spoken.length };
}

const ERRORS: Record<string, string> = {
  "not-allowed": desktop
    ? "Microphone access was denied. Allow Anastro under Microphone and Speech Recognition in System Settings → Privacy & Security to dictate."
    : "Microphone access was denied. Allow it in the browser's site settings to dictate.",
  "service-not-allowed": "This browser doesn't allow speech recognition here.",
  "audio-capture": "No microphone was found.",
  network: "Speech recognition needs a network connection.",
  "language-not-supported": "This browser can't recognize speech in the dictation language. Pick another in Settings → Interface.",
};

export type DictationPhase = "idle" | "listening" | "finishing";

/**
 * Listening, and what's been heard so far; `onText` gets the transcript
 * once it's finished, never after a cancel.
 */
export function useDictation(onText: (text: string) => void) {
  const [phase, setPhase] = useState<DictationPhase>("idle");
  const [heard, setHeard] = useState("");
  const rec = useRef<Recognition | null>(null);
  const finals = useRef("");
  const cancelled = useRef(false);
  const deliver = useRef(onText);
  useLayoutEffect(() => {
    deliver.current = onText;
  });
  useEffect(
    () => () => {
      cancelled.current = true;
      rec.current?.abort();
    },
    [],
  );
  const start = () => {
    const Speech = speechRecognition();
    if (!Speech || rec.current) return;
    const r = new Speech();
    r.lang = useVoice.getState().lang || navigator.language;
    r.continuous = true;
    r.interimResults = true;
    finals.current = "";
    cancelled.current = false;
    r.onresult = (e) => {
      let done = "";
      let pending = "";
      for (let i = 0; i < e.results.length; i++) {
        const res = e.results[i];
        if (res.isFinal) done += res[0].transcript;
        else pending += res[0].transcript;
      }
      finals.current = done;
      setHeard(done + pending);
    };
    r.onerror = (e) => {
      if (e.error !== "aborted" && e.error !== "no-speech") notify(ERRORS[e.error] ?? `Dictation stopped: ${e.error}.`);
    };
    r.onend = () => {
      rec.current = null;
      setPhase("idle");
      setHeard("");
      const text = finals.current.trim();
      if (!cancelled.current && text) deliver.current(text);
    };
    rec.current = r;
    setPhase("listening");
    try {
      r.start();
    } catch (e) {
      rec.current = null;
      setPhase("idle");
      notify(`Couldn't start dictation: ${e instanceof Error ? e.message : String(e)}`);
    }
  };
  const finish = () => {
    if (!rec.current) return;
    setPhase("finishing");
    rec.current.stop();
  };
  const cancel = () => {
    if (!rec.current) return;
    cancelled.current = true;
    rec.current.abort();
  };
  return { supported: !!speechRecognition(), phase, heard, start, finish, cancel, toggle: () => (rec.current ? finish() : start()) };
}
