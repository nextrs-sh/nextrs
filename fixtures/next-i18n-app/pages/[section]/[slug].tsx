import type { GetServerSideProps } from "next";
import { Show } from "../../lib/show";

// A Pages Router dynamic route that also matches the App Router's
// /blog/[slug] paths: where next start skips the App Router route under a
// locale, the scan goes on to this one.
type Props = { locale: string; section: string; slug: string };

export const getServerSideProps: GetServerSideProps<Props> = async ({ locale, params }) => ({
  props: { locale: locale ?? "", section: String(params?.section), slug: String(params?.slug) },
});

export default function Section({ locale, section, slug }: Props) {
  return <Show kind="pages-section" value={`${locale}|${section}|${slug}`} />;
}
