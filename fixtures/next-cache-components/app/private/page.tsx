import { Suspense } from "react";
import { getPrivate } from "../data";

// "use cache: private" per user (cookie `user`, header `x-user`).
async function Private({ searchParams }: { searchParams: Promise<{ tag?: string }> }) {
  const tag = (await searchParams).tag ?? "t";
  const first = await getPrivate(tag);
  const second = await getPrivate(tag);
  return (
    <>
      <p id="private">{`user=${first.user} via=${first.via} tag=${first.tag} hit=${first.hit} at=${first.at}`}</p>
      <p id="private-again">{`same=${first.at === second.at && first.hit === second.hit}`}</p>
    </>
  );
}

export default function Page({ searchParams }: { searchParams: Promise<{ tag?: string }> }) {
  return (
    <main>
      <Suspense fallback={<p>loading</p>}>
        <Private searchParams={searchParams} />
      </Suspense>
    </main>
  );
}
