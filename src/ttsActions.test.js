import { beforeEach, describe, expect, it, vi } from "vitest";
import { FeatureUnavailableError } from "./featureActionGuard.js";
import { stopSpeaking } from "./ttsActions.js";

const backend = vi.hoisted(() => ({
  stopSpeaking: vi.fn(),
}));

vi.mock("./services/backend/platform.js", () => backend);

describe("text-to-speech stop action", () => {
  beforeEach(() => {
    backend.stopSpeaking.mockReset();
  });

  it.each(["macos", "windows", "linux"])(
    "only invokes stop_speaking and updates stopped state on %s",
    async (platform) => {
      const onStopped = vi.fn();
      backend.stopSpeaking.mockResolvedValueOnce(undefined);

      await expect(
        stopSpeaking({ build: "production", platform }, onStopped),
      ).resolves.toBeUndefined();

      expect(backend.stopSpeaking).toHaveBeenCalledOnce();
      expect(backend.stopSpeaking).toHaveBeenCalledWith();
      expect(onStopped).toHaveBeenCalledOnce();
    },
  );

  it("does not invoke or mutate state when the platform is unavailable", async () => {
    const onStopped = vi.fn();

    await expect(
      stopSpeaking({ build: "development", platform: "unknown" }, onStopped),
    ).rejects.toBeInstanceOf(FeatureUnavailableError);

    expect(backend.stopSpeaking).not.toHaveBeenCalled();
    expect(onStopped).not.toHaveBeenCalled();
  });
});
