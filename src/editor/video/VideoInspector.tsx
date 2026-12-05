import { memo, type ReactElement } from "react";
import { Tabs, TabsContent, TabsList, TabsTrigger } from "@/components/ui/tabs";
import { INSPECTOR_TABS, type InspectorTab, isInspectorTab } from "./constants";
import { AudioTab } from "./inspector/AudioTab";
import { CameraTab } from "./inspector/CameraTab";
import { CanvasTab } from "./inspector/CanvasTab";
import type { InspectorContext } from "./inspector/InspectorGroup";
import { MotionTab } from "./inspector/MotionTab";

const PANELS: Record<InspectorTab, (ctx: InspectorContext) => ReactElement> = {
  canvas: CanvasTab,
  motion: MotionTab,
  audio: AudioTab,
  camera: CameraTab,
};

interface VideoInspectorProps {
  visible: boolean;
  tab: InspectorTab;
  onTabChange: (tab: InspectorTab) => void;
  context: InspectorContext;
}

export const VideoInspector = memo(function VideoInspector({
  visible,
  tab,
  onTabChange,
  context,
}: VideoInspectorProps) {
  return (
    <aside
      className="ve-inspector"
      id="ve-inspector"
      data-tour="inspector"
      aria-label="Inspector"
      data-key-scope="inspector"
      inert={!visible}
    >
      <Tabs
        className="ve-inspector-inner gap-0"
        value={tab}
        onValueChange={(next) => {
          if (isInspectorTab(next)) onTabChange(next);
        }}
      >
        <div className="ve-insp-tabs">
          <TabsList aria-label="Inspector" className="w-full">
            {INSPECTOR_TABS.map((t) => (
              <TabsTrigger key={t.value} value={t.value}>
                {t.label}
              </TabsTrigger>
            ))}
          </TabsList>
        </div>
        {INSPECTOR_TABS.map((t) => {
          const Panel = PANELS[t.value];
          return (
            <TabsContent key={t.value} value={t.value} className="flex min-h-0 flex-col">
              <div className="ve-insp-scroll scroll-y">
                <Panel {...context} />
              </div>
            </TabsContent>
          );
        })}
      </Tabs>
    </aside>
  );
});
