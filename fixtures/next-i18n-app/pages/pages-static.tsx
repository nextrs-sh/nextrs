import type { GetStaticProps } from "next";
import { Show } from "../lib/show";

type Props = { locale: string };

export const getStaticProps: GetStaticProps<Props> = async ({ locale }) => ({ props: { locale: locale ?? "" } });

export default function PagesStatic({ locale }: Props) {
  return <Show kind="pages-static" value={locale} />;
}
