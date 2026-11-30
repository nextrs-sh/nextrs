import Link from "next/link";
import { PHOTOS } from "./lib/photos";

export default function Gallery() {
  return (
    <section id="gallery">
      <h1>Gallery</h1>
      <ul>
        {PHOTOS.map((id) => (
          <li key={id}>
            <Link href={`/photo/${id}`} id={`root-photo-${id}`}>
              photo {id}
            </Link>
          </li>
        ))}
      </ul>
      <Link href="/docs/guide/intro" id="root-docs">docs guide intro</Link>
    </section>
  );
}
