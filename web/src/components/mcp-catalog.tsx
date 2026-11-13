import { useMutation } from "@tanstack/react-query";
import { useState } from "react";
import { api, call, errorMessage } from "@/api/client";
import { Button } from "./ui/button";
import { Input } from "./ui/input";

type Item = {
  name: string;
  description?: string;
  uri?: string;
  uriTemplate?: string;
  arguments?: { name: string; description?: string; required?: boolean }[];
};
/** Display server content as text. A remote prompt cannot install instructions into a thread. */
export function McpCatalog({ server }: { server: string }) {
  const [kind, setKind] = useState("resources/list");
  const [items, setItems] = useState<Item[]>([]);
  const [cursor, setCursor] = useState<string>();
  const [output, setOutput] = useState<unknown>();
  const [args, setArgs] = useState<Record<string, string>>({});
  const [uri, setUri] = useState("");
  const request = async (
    method: string,
    params: Record<string, unknown> = {},
  ) =>
    call(
      api.POST("/v1/mcp-servers/{id}/catalog", {
        params: { path: { id: server } },
        body: { server, method, params: params as Record<string, never> },
      }),
    );
  const browse = useMutation({
    mutationFn: async ({
      method,
      more,
    }: {
      method: string;
      more?: boolean;
    }) => {
      const result = (await request(
        method,
        more && cursor ? { cursor } : {},
      )) as Record<string, unknown>;
      const next = (result.resources ??
        result.prompts ??
        result.resourceTemplates ??
        []) as Item[];
      setItems(more ? [...items, ...next] : next);
      setCursor(
        typeof result.nextCursor === "string" ? result.nextCursor : undefined,
      );
      setKind(method);
      setOutput(undefined);
    },
  });
  const read = useMutation({
    mutationFn: async ({
      method,
      params,
    }: {
      method: string;
      params: Record<string, unknown>;
    }) => setOutput(await request(method, params)),
  });
  return (
    <div className="mt-3 space-y-2">
      <div className="flex gap-2">
        <Button
          size="xs"
          variant="outline"
          onClick={() => browse.mutate({ method: "resources/list" })}
        >
          Resources
        </Button>
        <Button
          size="xs"
          variant="outline"
          onClick={() => browse.mutate({ method: "resources/templates/list" })}
        >
          Resource templates
        </Button>
        <Button
          size="xs"
          variant="outline"
          onClick={() => browse.mutate({ method: "prompts/list" })}
        >
          Prompts
        </Button>
      </div>
      {items.map((item) => (
        <div
          className="space-y-1 rounded border p-2 text-xs"
          key={item.uri ?? item.uriTemplate ?? item.name}
        >
          <p>
            {item.name}
            {item.description && ` · ${item.description}`}
          </p>
          {item.uriTemplate ? (
            <>
              <code>{item.uriTemplate}</code>
              <Input
                aria-label="Resource URI"
                placeholder="Resource URI"
                value={uri}
                onChange={(e) => setUri(e.target.value)}
              />
              <Button
                size="xs"
                disabled={!uri}
                onClick={() =>
                  read.mutate({ method: "resources/read", params: { uri } })
                }
              >
                Read resource
              </Button>
            </>
          ) : item.uri ? (
            <Button
              size="xs"
              variant="ghost"
              onClick={() =>
                read.mutate({
                  method: "resources/read",
                  params: { uri: item.uri },
                })
              }
            >
              Read {item.name}
            </Button>
          ) : (
            <>
              {item.arguments?.map((arg) => (
                <label className="block" key={arg.name}>
                  {arg.name}
                  {arg.required ? " *" : ""}
                  <Input
                    aria-label={`${item.name} ${arg.name}`}
                    value={args[`${item.name}/${arg.name}`] ?? ""}
                    onChange={(e) =>
                      setArgs({
                        ...args,
                        [`${item.name}/${arg.name}`]: e.target.value,
                      })
                    }
                  />
                </label>
              ))}
              <Button
                size="xs"
                onClick={() =>
                  read.mutate({
                    method: "prompts/get",
                    params: {
                      name: item.name,
                      arguments: Object.fromEntries(
                        (item.arguments ?? [])
                          .filter(
                            (arg) =>
                              args[`${item.name}/${arg.name}`] !== undefined,
                          )
                          .map((arg) => [
                            arg.name,
                            args[`${item.name}/${arg.name}`],
                          ]),
                      ),
                    },
                  })
                }
              >
                Get prompt
              </Button>
            </>
          )}
        </div>
      ))}
      {cursor && (
        <Button
          size="xs"
          onClick={() => browse.mutate({ method: kind, more: true })}
        >
          Load more
        </Button>
      )}
      {output !== undefined && (
        <>
          <p className="text-xs text-muted-foreground">
            Content supplied by this remote server. Review it before using it.
          </p>
          <pre className="max-h-80 overflow-auto whitespace-pre-wrap text-xs">
            {JSON.stringify(output, null, 2)}
          </pre>
        </>
      )}
      {(browse.error || read.error) && (
        <p role="alert" className="text-xs">
          {errorMessage(browse.error ?? read.error)}
        </p>
      )}
    </div>
  );
}
