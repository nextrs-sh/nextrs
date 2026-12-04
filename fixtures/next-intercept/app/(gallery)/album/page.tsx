import Link from "next/link";

export default function Album() {
  return (
    <div id="album">
      <Link href="/album/art/1" id="album-art-1">art 1</Link>{" "}
      <Link href="/album/art/2" id="album-art-2">art 2</Link>{" "}
      <Link href="/album/sketch/1" id="album-sketch-1">sketch 1</Link>
    </div>
  );
}
