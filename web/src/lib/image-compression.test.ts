import { afterEach, expect, test, vi } from "vitest";
import { compressImage, fitEdge } from "./image-compression";

afterEach(() => vi.restoreAllMocks());

test("an image fits 2000 pixels on its longest edge, and never grows", () => {
  expect(fitEdge(4000, 3000)).toEqual({ width: 2000, height: 1500 });
  expect(fitEdge(1000, 3000)).toEqual({ width: 667, height: 2000 });
  expect(fitEdge(800, 600)).toEqual({ width: 800, height: 600 });
});

/** A browser that draws: encodings shrink with the quality and size asked for. */
function drawing(width: number, height: number) {
  vi.stubGlobal("createImageBitmap", async () => ({ width, height, close: vi.fn() }));
  const sizes: { width: number; type: string; quality?: number }[] = [];
  vi.spyOn(HTMLCanvasElement.prototype, "getContext").mockReturnValue({ drawImage: vi.fn() } as never);
  vi.spyOn(HTMLCanvasElement.prototype, "toBlob").mockImplementation(function (this: HTMLCanvasElement, done, type = "image/png", quality = 1) {
    sizes.push({ width: this.width, type, quality });
    done(new Blob([new Uint8Array(Math.round(this.width * quality * (type === "image/png" ? 4 : 1)))], { type }));
  });
  return sizes;
}

test("a large screenshot is fitted, then re-encoded as JPEG until it fits", async () => {
  const sizes = drawing(4000, 3000);
  const png = new File([new Uint8Array(10_000)], "shot.png", { type: "image/png" });
  const out = await compressImage(png, 1_800);
  expect(out).toMatchObject({ name: "shot.jpg", type: "image/jpeg" });
  expect(out!.size).toBeLessThanOrEqual(1_800);
  expect(sizes[0]).toMatchObject({ width: 2000, type: "image/png" });
});

test("one within both limits is kept as it is; a GIF, or nothing that fits, isn't touched", async () => {
  drawing(800, 600);
  const small = new File([new Uint8Array(100)], "a.png", { type: "image/png" });
  expect(await compressImage(small, 1_000)).toBe(small);
  expect(await compressImage(new File([new Uint8Array(100)], "a.gif", { type: "image/gif" }), 10)).toBeNull();
  expect(await compressImage(new File([new Uint8Array(5_000)], "b.jpg", { type: "image/jpeg" }), 1)).toBeNull();
});
