import { expect, test } from "vitest";
import { MAX_STASH, useDrafts } from "./drafts";

test("a draft's files are kept per draft", () => {
  const d = useDrafts.getState();
  d.setFiles("t1", [{ name: "a.png", media_type: "image/png", data: "eA==" }]);
  d.setFiles("t2", [{ name: "b.txt", media_type: "text/plain", data: "aGk=" }]);
  d.setFiles("t2", (have) => [...have, { name: "c.png", media_type: "image/png", data: "y".repeat(100) }]);
  expect(useDrafts.getState().files.t2.map((f) => f.name)).toEqual(["b.txt", "c.png"]);

  useDrafts.getState().setFiles("t1", []);
  expect(useDrafts.getState().files.t1).toBeUndefined();
});

test("the stash keeps the newest prompts", () => {
  useDrafts.setState({ files: {}, stash: [] });
  for (let i = 0; i <= MAX_STASH; i++) useDrafts.getState().stashPrompt(`p${i}`, []);
  const { stash } = useDrafts.getState();
  expect(stash).toHaveLength(MAX_STASH);
  expect(stash[0].text).toBe(`p${MAX_STASH}`);
  expect(stash.at(-1)?.text).toBe("p1");

  expect(useDrafts.getState().unstash(stash[0].id)?.text).toBe(`p${MAX_STASH}`);
  expect(useDrafts.getState().unstash(stash[0].id)).toBeUndefined();
  expect(useDrafts.getState().stash).toHaveLength(MAX_STASH - 1);
});
