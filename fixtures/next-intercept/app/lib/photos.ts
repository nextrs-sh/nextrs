// Photos 1 and 2 are prerendered (generateStaticParams); others render on
// demand.
export const PHOTOS = ["1", "2", "3", "4"];
export const PRERENDERED = ["1", "2"];

export function title(id: string): string {
  return `Photo ${id}`;
}
