import { Suspense } from "react";
import { connection } from "next/server";
import { getDefault } from "../data";

async function Value({ searchParams }: { searchParams: Promise<{ key?: string }> }) {
  await connection();
  const key = (await searchParams).key ?? "k";
  const value = await getDefault(key);
  return <p id="value">{`key=${value.key} hit=${value.hit} at=${value.at}`}</p>;
}

export default function Page({ searchParams }: { searchParams: Promise<{ key?: string }> }) {
  return (
    <main>
      <Suspense fallback={<p>loading</p>}>
        <Value searchParams={searchParams} />
      </Suspense>
    </main>
  );
}
