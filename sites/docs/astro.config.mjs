// @ts-check
import { defineConfig } from "astro/config";
import starlight from "@astrojs/starlight";

export default defineConfig({
  site: "https://docs.anastro.dev",
  integrations: [
    starlight({
      title: "Anastro",
      description:
        "Coding agents that reach the machines they need, on hardware you own: durable threads, microVM machines and snapshotted workspaces.",
      logo: { light: "./src/assets/mark-ink.svg", dark: "./src/assets/mark.svg" },
      favicon: "/favicon.svg",
      social: [
        { icon: "github", label: "GitHub", href: "https://github.com/leftshiftlabs/anastro" },
      ],
      editLink: {
        baseUrl: "https://github.com/leftshiftlabs/anastro/edit/main/sites/docs/",
      },
      customCss: ["./src/styles/theme.css"],
      lastUpdated: true,
      sidebar: [
        {
          label: "Start here",
          items: [
            { slug: "index", label: "What is Anastro?" },
            "start/how-it-works",
            "start/requirements",
            "start/quickstart",
          ],
        },
        { label: "Using Anastro", items: [{ autogenerate: { directory: "using" } }] },
        { label: "Running a cluster", items: [{ autogenerate: { directory: "operate" } }] },
        { label: "Reference", items: [{ autogenerate: { directory: "reference" } }] },
        { label: "Contributing", collapsed: true, items: [{ autogenerate: { directory: "contributing" } }] },
      ],
    }),
  ],
});
