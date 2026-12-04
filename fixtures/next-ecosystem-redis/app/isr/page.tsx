import { getIsr } from "../data";

// Prerendered at build; served from the legacy cacheHandler and
// regenerated in the background 3 s after each generation.
export default async function Page() {
  const value = await getIsr();
  return <p id="value">{`key=${value.key} hit=${value.hit} at=${value.at}`}</p>;
}
