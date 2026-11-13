// Observe Anastro's process OSC and shell titles without changing the bytes Ghostty parses.
export class TerminalMetadata {
  private state: "text" | "escape" | "osc" | "oscEscape" | "string" | "stringEscape" = "text";
  private value = "";
  private overflow = false;
  private readonly decoder = new TextDecoder();

  constructor(private readonly onOsc: (code: number, value: string) => void) {}

  write(data: string | Uint8Array): void {
    const text = typeof data === "string" ? data : this.decoder.decode(data, { stream: true });
    if (this.state === "text" && !text.includes("\x1b")) return;
    for (const char of text) {
      if (char === "\x18" || char === "\x1a") {
        this.state = "text";
        this.value = "";
      } else if (this.state === "text") {
        if (char === "\x1b") this.state = "escape";
      } else if (this.state === "escape") {
        if (char === "]") {
          this.state = "osc";
          this.value = "";
          this.overflow = false;
        } else if ("PX^_".includes(char)) this.state = "string";
        else this.state = char === "\x1b" ? "escape" : "text";
      } else if (this.state === "string" || this.state === "stringEscape") {
        if (this.state === "stringEscape" && char === "\\") this.state = "text";
        else this.state = char === "\x1b" ? "stringEscape" : "string";
      } else if (char === "\x07" || (this.state === "oscEscape" && char === "\\")) {
        if (!this.overflow) {
          const match = /^(0|2|6973);([\s\S]*)$/.exec(this.value);
          if (match) this.onOsc(Number(match[1]), match[2]);
        }
        this.value = "";
        this.state = "text";
      } else if (char === "\x1b") {
        this.state = "oscEscape";
      } else if (this.state === "oscEscape") {
        this.state = "text";
        this.value = "";
      } else if (!this.overflow) {
        if (this.value.length < 4_096) this.value += char;
        else {
          this.value = "";
          this.overflow = true;
        }
      }
    }
  }
}
