import { getRouteData } from "../../data";

// A static route handler (an APP_ROUTE entry in the legacy cacheHandler).
export async function GET() {
  return Response.json(await getRouteData());
}
