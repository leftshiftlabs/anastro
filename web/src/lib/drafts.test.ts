import { expect, test } from "vitest";
import { MAX_STASH, PERSISTED_FILE_CHARS, useDrafts } from "./drafts";

test("a draft's files are kept per draft, and a reload keeps what fits", async () => {
  const big = "x".repeat(PERSISTED_FILE_CHARS - 10);
  const d = useDrafts.getState();
  d.setFiles("t1", [{ name: "a.png", media_type: "image/png", data: big }]);
  d.setFiles("t2", [{ name: "b.txt", media_type: "text/plain", data: "aGk=" }]);
  d.setFiles("t2", (have) => [...have, { name: "c.png", media_type: "image/png", data: "y".repeat(100) }]);
  expect(useDrafts.getState().files.t2.map((f) => f.name)).toEqual(["b.txt", "c.png"]);

  const stored = localStorage.getItem("anastro.drafts")!;
  useDrafts.setState({ files: {} });
  localStorage.setItem("anastro.drafts", stored);
  await useDrafts.persist.rehydrate();
  // The second draft's small file fits beside the first's; its large one doesn't.
  expect(useDrafts.getState().files.t1[0].data).toBe(big);
  expect(useDrafts.getState().files.t2.map((f) => f.name)).toEqual(["b.txt"]);

  useDrafts.getState().setFiles("t1", []);
  expect(useDrafts.getState().files.t1).toBeUndefined();
});

test("the stash keeps the newest prompts, and a reload keeps them", async () => {
  useDrafts.setState({ files: {}, stash: [] });
  for (let i = 0; i <= MAX_STASH; i++) useDrafts.getState().stashPrompt(`p${i}`, []);
  const { stash } = useDrafts.getState();
  expect(stash).toHaveLength(MAX_STASH);
  expect(stash[0].text).toBe(`p${MAX_STASH}`);
  expect(stash.at(-1)?.text).toBe("p1");

  const stored = localStorage.getItem("anastro.drafts")!;
  useDrafts.setState({ stash: [] });
  localStorage.setItem("anastro.drafts", stored);
  await useDrafts.persist.rehydrate();
  expect(useDrafts.getState().stash.map((e) => e.text)).toEqual(stash.map((e) => e.text));

  expect(useDrafts.getState().unstash(stash[0].id)?.text).toBe(`p${MAX_STASH}`);
  expect(useDrafts.getState().unstash(stash[0].id)).toBeUndefined();
  expect(useDrafts.getState().stash).toHaveLength(MAX_STASH - 1);
});
