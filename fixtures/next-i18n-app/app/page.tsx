import Link from "next/link";
import { Show } from "../lib/show";

export default function Home() {
  return (
    <>
      <Show kind="app-home" value="static" />
      <nav>
        <Link href="/about" id="to-about">about</Link>{" "}
        <Link href="/blog/hello" id="to-blog">blog</Link>{" "}
        <Link href="/pages-ssr" id="to-pages">pages</Link>{" "}
        <Link href="/fr/pages-ssr" id="to-fr-pages">pages (fr)</Link>
      </nav>
    </>
  );
}
