import type { GetServerSideProps } from "next";
import Link from "next/link";
import { Show } from "../lib/show";

type Props = { locale: string; user: string };

export const getServerSideProps: GetServerSideProps<Props> = async ({ locale, req }) => ({
  props: { locale: locale ?? "", user: String(req.headers["x-user"] ?? "") },
});

export default function PagesSsr({ locale, user }: Props) {
  return (
    <>
      <Show kind="pages-ssr" value={`${locale}|${user}`} />
      <nav>
        <Link href="/pages-static" locale="de" id="to-de-static">static (de)</Link>{" "}
        <Link href="/pages-static" id="to-static">static</Link>{" "}
        <Link href="/about" id="to-app-about">about (App Router)</Link>{" "}
        <Link href="/blog/from-pages" locale={false} id="to-app-blog">blog (App Router)</Link>
      </nav>
    </>
  );
}
