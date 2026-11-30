// The fixture's marked elements, read by the suites.
export function Show({ kind, value }: { kind: string; value: string }) {
  return (
    <main>
      <h1 id="title">{kind}</h1>
      <p id="info">{value}</p>
    </main>
  );
}
