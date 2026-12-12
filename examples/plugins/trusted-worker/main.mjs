import { serve } from "./sdk.mjs";

serve({
  commands: {
    async increment(args, host) {
      const old = await host.storage.get("count") ?? 0;
      const count = old + (Number.isSafeInteger(args?.amount) ? args.amount : 1);
      await host.storage.set("count", count);
      return { count, storage: await host.has("storage.get"), network: await host.has("http.fetch") };
    },
  },
  hooks: {
    async "prompt.before"(event, host) {
      await host.notifications.show(`示例钩子收到了 ${[...event.text].length} 个字符`);
    },
  },
});
