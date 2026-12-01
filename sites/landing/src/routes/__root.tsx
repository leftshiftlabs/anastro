import { HeadContent, Link, Outlet, createRootRoute } from "@tanstack/react-router";
import mark from "@anastro/brand/mark.svg";
import { docsUrl, githubUrl, releasesUrl } from "../links";

export const Route = createRootRoute({
  component: Root,
  head: () => ({ meta: [{ title: "Anastro — Own your agent software factory" }] }),
  notFoundComponent: NotFound,
});

function Root() {
  return (
    <div className="flex min-h-dvh flex-col">
      <HeadContent />
      <header className="mx-auto flex w-full max-w-6xl items-center justify-between gap-6 px-5 py-5 sm:px-8">
        <Link to="/" className="flex items-center gap-2.5 rounded-md">
          <img src={mark} alt="" width={28} height={28} />
          <span className="display text-lg">Anastro</span>
        </Link>
        <nav className="-mr-2 flex items-center text-[0.95rem] text-muted sm:gap-1">
          <a className="rounded-md px-2 py-1.5 hover:text-ink sm:px-3" href={docsUrl}>
            Docs
          </a>
          <Link
            to="/security"
            className="rounded-md px-2 py-1.5 hover:text-ink sm:px-3"
            activeProps={{ className: "text-ink" }}
          >
            Security
          </Link>
          <a className="rounded-md px-2 py-1.5 hover:text-ink sm:px-3" href={githubUrl}>
            GitHub
          </a>
        </nav>
      </header>
      <main className="flex-1">
        <Outlet />
      </main>
      <footer className="border-t border-rule">
        <div className="mx-auto flex w-full max-w-6xl flex-wrap items-center justify-between gap-4 px-5 py-8 text-sm text-muted sm:px-8">
          <span className="flex items-center gap-2">
            <img src={mark} alt="" width={20} height={20} />
            Anastro is open source under the AGPL-3.0 license.
          </span>
          <span className="flex flex-wrap gap-5">
            <a className="hover:text-ink" href={`${docsUrl}/start/quickstart/`}>
              Quickstart
            </a>
            <a className="hover:text-ink" href={releasesUrl}>
              Releases
            </a>
            <a className="hover:text-ink" href={docsUrl}>
              Docs
            </a>
            <a className="hover:text-ink" href={githubUrl}>
              GitHub
            </a>
          </span>
        </div>
      </footer>
    </div>
  );
}

function NotFound() {
  return (
    <section className="mx-auto max-w-6xl px-5 py-24 sm:px-8">
      <h1 className="display text-4xl">No page here</h1>
      <p className="mt-4 text-muted">
        This address doesn't match a page.{" "}
        <Link to="/" className="text-agent underline underline-offset-4">
          Go to the home page
        </Link>{" "}
        or{" "}
        <a href={docsUrl} className="text-agent underline underline-offset-4">
          search the docs
        </a>
        .
      </p>
    </section>
  );
}
