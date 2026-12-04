// A static page without "use cache": prerendered by next build, then served
// through the legacy cacheHandler until revalidatePath("/plain").
const BUILT = Date.now();

export default function Page() {
  return <p id="value">{`plain at=${BUILT}`}</p>;
}
