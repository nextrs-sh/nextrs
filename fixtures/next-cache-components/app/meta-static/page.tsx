import type { Metadata } from "next";

// A fully static route in a Cache Components build (no postponed state):
// served from its prerender. next start renders it on demand for
// HTML-limited bots (htmlLimitedBots), whose metadata must be in <head>.
export async function generateMetadata(): Promise<Metadata> {
  return { title: "meta-static title", description: "meta-static description" };
}

export default function Page() {
  return <p id="meta-static">static page with metadata</p>;
}
