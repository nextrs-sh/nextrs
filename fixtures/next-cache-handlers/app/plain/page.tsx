// A static page without "use cache": prerendered by next build, served by
// NextRS from memory until a revalidation reaches it (revalidatePath).
const BUILT = Date.now();

export default function Page() {
  return <p id="value">{`plain at=${BUILT}`}</p>;
}
