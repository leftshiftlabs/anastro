import { describe, expect, it } from "vitest";
import { allowed, type AllowRule } from "./approvals";

describe("remembered approval matching", () => {
  it("matches shell commands exactly, treating glob and metacharacters as literal text", () => {
    const pattern = "ls src/*";
    const rules: AllowRule[] = [{ tool: "bash", pattern, kind: "exact" }];
    expect(allowed(rules, "bash", pattern)).toBe(true);
    for (const command of [
      "ls src/file.ts",
      "ls src/*; rm -rf /",
      "ls src/* && attacker",
      "ls src/* | attacker",
      "ls src/*$(attacker)",
      "ls src/* `attacker`",
      "ls  src/*",
      "ls 'src/*'",
      "ls src/* ",
    ]) {
      expect(allowed(rules, "bash", command), command).toBe(false);
    }
  });

  it("matches quotes, whitespace, separators, and command substitutions only byte for byte", () => {
    const pattern = `printf '%s' "a b"; echo $(pwd)`;
    const rules: AllowRule[] = [{ tool: "bash", pattern, kind: "exact" }];
    expect(allowed(rules, "bash", pattern)).toBe(true);
    expect(allowed(rules, "bash", `${pattern} ; attacker`)).toBe(false);
    expect(allowed(rules, "bash", pattern.replace("a b", "a  b"))).toBe(false);
    expect(allowed(rules, "bash", pattern.replace("$(pwd)", "$(attacker)"))).toBe(false);
  });

  it("does not interpret legacy trailing-star patterns as prefixes", () => {
    const rules = [{ tool: "bash", pattern: "ls src/*" }];
    expect(allowed(rules, "bash", "ls src/*")).toBe(true);
    expect(allowed(rules, "bash", "ls src/file")).toBe(false);
    expect(allowed(rules, "bash", "ls src/*; attacker")).toBe(false);
  });

  it("fails closed on legacy command patterns but preserves the old MCP sentinel", () => {
    expect(allowed([{ tool: "bash", pattern: "ls src/*" }], "bash", "ls src/file")).toBe(false);
    expect(allowed([{ tool: "mcp__fake__echo", pattern: "*" }], "mcp__fake__echo", "args")).toBe(true);
  });

  it("supports explicit tool-wide rules", () => {
    const rules: AllowRule[] = [{ tool: "mcp__fake__echo", pattern: "", kind: "tool" }];
    expect(allowed(rules, "mcp__fake__echo", "any arguments")).toBe(true);
    expect(allowed(rules, "mcp__other__echo", "any arguments")).toBe(false);
    expect(
      allowed([{ tool: "mcp__fake__echo", pattern: "prefix*", kind: "exact" }], "mcp__fake__echo", "prefix and more"),
    ).toBe(false);
    expect(allowed([{ tool: "bash", pattern: "", kind: "tool" }], "bash", "attacker")).toBe(false);
  });
});
