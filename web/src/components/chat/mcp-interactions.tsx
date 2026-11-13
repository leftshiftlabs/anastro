import { useMutation, useQuery, useQueryClient } from "@tanstack/react-query";
import { useState } from "react";
import { api, call, errorMessage } from "@/api/client";
import type { components } from "@/api/cluster";
import { Button } from "@/components/ui/button";
import { Input } from "@/components/ui/input";

type Interaction = components["schemas"]["McpInteraction"];
type Property = {
  type: string;
  title?: string;
  description?: string;
  enum?: string[];
  default?: string | number | boolean;
};
type SamplingMessage = {
  role: string;
  content: { type: string; text: string };
};

/** Server requests always go to the person, even in full-access threads. */
export function McpInteractions({ thread }: { thread: string }) {
  const key = ["mcp-interactions", thread];
  const qc = useQueryClient();
  const pending = useQuery({
    queryKey: key,
    queryFn: () =>
      call(
        api.GET("/v1/threads/{id}/mcp/interactions", {
          params: { path: { id: thread } },
        }),
      ),
    refetchInterval: 1000,
  });
  const status = useQuery({
    queryKey: ["mcp-status", thread],
    queryFn: () =>
      call(
        api.GET("/v1/threads/{id}/mcp/status", {
          params: { path: { id: thread } },
        }),
      ),
    refetchInterval: 30_000,
  });
  const missing =
    status.data?.filter(
      (s) => s.status === "not_connected" || s.status === "needs_auth",
    ) ?? [];
  return (
    <>
      {missing.length > 0 && (
        <p className="p-2 text-xs text-warning-foreground">
          Connect {missing.map((s) => s.name).join(", ")} in{" "}
          <a href="/settings/mcp" className="underline">
            MCP settings
          </a>{" "}
          to use their tools.
        </p>
      )}
      {pending.data?.map((request) => (
        <InteractionCard
          key={request.id}
          thread={thread}
          request={request}
          done={() => void qc.invalidateQueries({ queryKey: key })}
        />
      ))}
    </>
  );
}

function InteractionCard({
  thread,
  request: r,
  done,
}: {
  thread: string;
  request: Interaction;
  done(): void;
}) {
  const params = r.params as Record<string, unknown>;
  const schema = params.requestedSchema as
    | { properties?: Record<string, Property>; required?: string[] }
    | undefined;
  const [values, setValues] = useState<
    Record<string, string | number | boolean>
  >(() =>
    Object.fromEntries(
      Object.entries(schema?.properties ?? {}).flatMap(([name, p]) =>
        p.default !== undefined
          ? [[name, p.default]]
          : p.type === "boolean"
            ? [[name, false]]
            : p.type === "string" && !p.enum && schema?.required?.includes(name)
              ? [[name, ""]]
              : [],
      ),
    ),
  );
  const [messages, setMessages] = useState<SamplingMessage[]>(
    (params.messages as SamplingMessage[]) ?? [],
  );
  const [system, setSystem] = useState(String(params.systemPrompt ?? ""));
  const [limit, setLimit] = useState(Number(params.maxTokens ?? 1024));
  const [response, setResponse] = useState(
    String((params.content as { text?: string })?.text ?? ""),
  );
  const elicitation = r.method === "elicitation/create";
  const review = r.method === "sampling/review";
  const respond = useMutation({
    mutationFn: async (action: string) =>
      call(
        api.POST("/v1/threads/{id}/mcp/interactions/{interaction}", {
          params: { path: { id: thread, interaction: r.id } },
          body: {
            action,
            content:
              action !== "accept"
                ? undefined
                : elicitation
                  ? values
                  : review
                    ? response
                    : {
                        messages,
                        systemPrompt: system,
                        maxTokens: limit,
                        includeContext: "none",
                      },
          },
        }),
      ),
    onSuccess: done,
  });
  return (
    <section
      className="space-y-2 rounded border border-warning p-3"
      aria-label={`${r.server} request`}
    >
      <p className="text-sm font-medium">
        {r.server} requests{" "}
        {elicitation
          ? "information"
          : review
            ? "permission to share this response"
            : "a model response"}
      </p>
      <p className="text-xs text-muted-foreground">
        {elicitation
          ? "Only send information you intend to share with this server. Never enter passwords, tokens or other credentials."
          : review
            ? "Review the generated response before returning it to the server."
            : "This uses your organization's default inference model. No thread or other-server context is included. Review and edit the prompt before approving."}
      </p>
      {elicitation ? (
        <>
          <p className="whitespace-pre-wrap text-sm">
            {String(params.message ?? "")}
          </p>
          {Object.entries(schema?.properties ?? {}).map(([name, p]) => (
            <label className="block text-xs" key={name}>
              {p.title ?? name}
              {schema?.required?.includes(name) && " *"}
              {p.description && <span> · {p.description}</span>}
              {p.enum ? (
                <select
                  aria-label={name}
                  value={
                    Object.hasOwn(values, name)
                      ? String(values[name])
                      : enumPlaceholder(p.enum)
                  }
                  onChange={(e) => {
                    const entries = Object.entries(values).filter(
                      ([key]) => key !== name,
                    );
                    if (e.target.value !== enumPlaceholder(p.enum!))
                      entries.push([name, e.target.value]);
                    setValues(Object.fromEntries(entries));
                  }}
                >
                  <option value={enumPlaceholder(p.enum)}>Choose</option>
                  {p.enum.map((v) => (
                    <option value={v} key={v}>
                      {v.trim() !== v || v === "" ? JSON.stringify(v) : v}
                    </option>
                  ))}
                </select>
              ) : p.type === "boolean" ? (
                <input
                  type="checkbox"
                  aria-label={name}
                  checked={values[name] === true}
                  onChange={(e) =>
                    setValues({ ...values, [name]: e.target.checked })
                  }
                />
              ) : (
                <Input
                  aria-label={name}
                  type={p.type === "string" ? "text" : "number"}
                  value={String(values[name] ?? "")}
                  onChange={(e) => {
                    const entries = Object.entries(values).filter(
                      ([key]) => key !== name,
                    );
                    if (p.type === "string" || e.target.value !== "")
                      entries.push([
                        name,
                        p.type === "string"
                          ? e.target.value
                          : Number(e.target.value),
                      ]);
                    setValues(Object.fromEntries(entries));
                  }}
                />
              )}
            </label>
          ))}
        </>
      ) : review ? (
        <label className="block text-xs">
          Response to share
          <textarea
            className="mt-1 max-h-64 min-h-32 w-full rounded border p-2 text-sm"
            aria-label="Response to share"
            value={response}
            onChange={(e) => setResponse(e.target.value)}
          />
        </label>
      ) : (
        <>
          <label className="block text-xs">
            System prompt
            <textarea
              className="mt-1 min-h-16 w-full rounded border p-2 text-sm"
              aria-label="System prompt"
              value={system}
              onChange={(e) => setSystem(e.target.value)}
            />
          </label>
          {messages.map((message, i) => (
            <label className="block text-xs" key={i}>
              {message.role} message {i + 1}
              <textarea
                className="mt-1 max-h-64 min-h-24 w-full rounded border p-2 text-sm"
                aria-label={`${message.role} message ${i + 1}`}
                value={message.content.text}
                onChange={(e) =>
                  setMessages(
                    messages.map((m, at) =>
                      at === i
                        ? {
                            ...m,
                            content: { type: "text", text: e.target.value },
                          }
                        : m,
                    ),
                  )
                }
              />
            </label>
          ))}
          <label className="block text-xs">
            Output limit, tokens
            <Input
              type="number"
              min={1}
              max={4096}
              aria-label="Output limit, tokens"
              value={limit}
              onChange={(e) => setLimit(Number(e.target.value))}
            />
          </label>
        </>
      )}
      {respond.error && <p role="alert">{errorMessage(respond.error)}</p>}
      <div className="flex gap-2">
        <Button
          size="xs"
          disabled={respond.isPending}
          onClick={() => respond.mutate("accept")}
        >
          {elicitation ? "Send" : review ? "Share response" : "Generate"}
        </Button>
        <Button
          size="xs"
          variant="outline"
          disabled={respond.isPending}
          onClick={() => respond.mutate("decline")}
        >
          Decline
        </Button>
        <Button
          size="xs"
          variant="ghost"
          disabled={respond.isPending}
          onClick={() => respond.mutate("cancel")}
        >
          Cancel
        </Button>
      </div>
    </section>
  );
}

function enumPlaceholder(values: string[]): string {
  let value = "__mcp_unset__";
  while (values.includes(value)) value += "_";
  return value;
}
