import { describe, expect, test } from "bun:test";
import { moodboardFromPrompt, REX_FILM_SPEC, templateFromMoodboard } from "../src/lib/moodboard";

describe("moodboard director", () => {
  test("clamps out-of-range camera and film parameters", () => {
    const tpl = templateFromMoodboard({
      id: "wild",
      name: "Wild",
      pitch: 90,
      yaw: -90,
      roll: 45,
      dof: 4,
      grain: -2,
      vignette: 3,
      webcamBgMode: "cutout",
    });
    expect(tpl.look.frame.pitch).toBe(35);
    expect(tpl.look.frame.yaw).toBe(-35);
    expect(tpl.look.frame.roll).toBe(20);
    expect(tpl.look.frame.dof).toBe(1);
    expect(tpl.look.frame.grain).toBe(0);
    expect(tpl.look.frame.vignette).toBe(1);
    expect(tpl.look.webcam.bg_mode).toBe("cutout");
  });

  test("REX_FILM_SPEC builds the filmed optical DoF + 24fps grain template", () => {
    const tpl = templateFromMoodboard(REX_FILM_SPEC);
    expect(tpl.look.frame.dof).toBeGreaterThan(0.2);
    expect(tpl.look.frame.grain).toBeGreaterThan(0.02);
    expect(tpl.look.frame.pitch).toBe(24);
    expect(tpl.look.frame.yaw).toBe(-28);
  });

  test("moodboardFromPrompt infers filmed macro, vertical, and webcam cutout", () => {
    const tpl = moodboardFromPrompt("Rex filmed macro reel 9:16 with transparent cutout speaker");
    expect(tpl.look.frame.aspect).toBe("9:16");
    expect(tpl.look.frame.dof).toBeGreaterThan(0.2);
    expect(tpl.look.webcam.bg_mode).toBe("cutout");
  });
});
