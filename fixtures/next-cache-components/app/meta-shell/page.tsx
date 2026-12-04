import type { Metadata } from "next";
import { Suspense } from "react";
import { connection } from "next/server";

// A Partial Prerendering shell with a dynamic hole and metadata.
export async function generateMetadata(): Promise<Metadata> {
  return { title: "meta-shell title", description: "meta-shell description" };
}

async function Now() {
  await connection();
  return <p id="now">{`at=${Date.now()}`}</p>;
}

export default function Page() {
  return (
    <main>
      <p id="meta-shell">shell</p>
      <Suspense fallback={<p>loading</p>}>
        <Now />
      </Suspense>
    </main>
  );
}
