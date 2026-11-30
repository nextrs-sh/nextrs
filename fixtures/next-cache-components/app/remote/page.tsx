import { Suspense } from "react";
import { connection } from "next/server";
import { getRemote } from "../data";

async function Remote({ searchParams }: { searchParams: Promise<{ key?: string }> }) {
  await connection();
  const key = (await searchParams).key ?? "r";
  const value = await getRemote(key);
  return <p id="remote">{`key=${value.key} hit=${value.hit} at=${value.at}`}</p>;
}

export default function Page({ searchParams }: { searchParams: Promise<{ key?: string }> }) {
  return (
    <main>
      <Suspense fallback={<p>loading</p>}>
        <Remote searchParams={searchParams} />
      </Suspense>
    </main>
  );
}
