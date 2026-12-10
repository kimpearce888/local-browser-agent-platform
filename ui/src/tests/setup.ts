// jsdom fetch stub: the Studio client hits relative URLs; tests assert
// shaping, never the network.
const calls: Array<{ path: string; init?: RequestInit }> = [];
export function testCalls() {
  return calls;
}
globalThis.fetch = (async (path: string, init?: RequestInit) => {
  calls.push({ path, init });
  return {
    ok: true,
    status: 200,
    text: async () => JSON.stringify({}),
  } as Response;
}) as typeof fetch;
