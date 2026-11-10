import { expect, test } from "vitest";
import { base64Blob, mediaOf } from "./media";

test("media by extension, in any case; anything else isn't", () => {
  expect(mediaOf("a/b/Logo.PNG")).toEqual({ kind: "image", mime: "image/png" });
  expect(mediaOf("song.mp3")?.kind).toBe("audio");
  expect(mediaOf("clip.webm")?.kind).toBe("video");
  expect(mediaOf("doc.pdf")).toEqual({ kind: "pdf", mime: "application/pdf" });
  expect([mediaOf("main.rs"), mediaOf("Makefile"), mediaOf("dir.png/file")]).toEqual([undefined, undefined, undefined]);
});

test("a blob of the bytes, typed", async () => {
  const blob = base64Blob(btoa("\x89PNG\0"), "image/png");
  expect(blob.type).toBe("image/png");
  expect([...new Uint8Array(await blob.arrayBuffer())]).toEqual([0x89, 0x50, 0x4e, 0x47, 0]);
});
