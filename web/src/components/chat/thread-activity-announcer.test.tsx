import { render, screen } from "@testing-library/react";
import { expect, test } from "vitest";
import { ThreadActivityAnnouncer } from "./thread-activity-announcer";

test("a polite live region says when the thread needs you and when its work is done", () => {
  const { rerender } = render(<ThreadActivityAnnouncer status="working" request={null} stopped={false} />);
  const region = screen.getByTestId("thread-activity");
  expect(region).toHaveAttribute("aria-live", "polite");
  expect(region).toHaveTextContent("");
  rerender(<ThreadActivityAnnouncer status="approval" request="a1" stopped={false} />);
  expect(region).toHaveTextContent("Needs approval");
  rerender(<ThreadActivityAnnouncer status="working" request={null} stopped={false} />);
  rerender(<ThreadActivityAnnouncer status="idle" request={null} stopped={false} />);
  expect(region).toHaveTextContent("Done");
});
