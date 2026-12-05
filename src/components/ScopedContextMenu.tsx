import {
  Fragment,
  type KeyboardEvent,
  type MouseEvent,
  type ReactNode,
  useRef,
  useState,
} from "react";
import {
  ContextMenu,
  ContextMenuCheckboxItem,
  ContextMenuContent,
  ContextMenuGroup,
  ContextMenuItem,
  ContextMenuLabel,
  ContextMenuRadioGroup,
  ContextMenuRadioItem,
  ContextMenuSeparator,
  ContextMenuShortcut,
  ContextMenuSub,
  ContextMenuSubContent,
  ContextMenuSubTrigger,
  ContextMenuTrigger,
} from "@/components/ui/context-menu";
import { Kbd } from "@/components/ui/kbd";
import { isTyping } from "../lib/dom";
import { arrangeMenu, hasActions, type MenuAction, type MenuSpec } from "../lib/menuModel";

const FOCUSABLE =
  'button, a[href], input, select, textarea, [tabindex]:not([tabindex="-1"]), [role="button"], [role="option"]';

/** The element a menu opened from should hand focus back to when it closes. */
function focusTargetOf(target: Element | null, region: HTMLElement | null): HTMLElement | null {
  const el = target?.closest<HTMLElement>(FOCUSABLE);
  if (el && region?.contains(el)) return el;
  return region;
}

/** True for the keys that open a context menu from the keyboard: the Menu key or Shift+F10. */
function isMenuKey(e: Pick<globalThis.KeyboardEvent, "key" | "shiftKey">): boolean {
  return e.key === "ContextMenu" || (e.shiftKey && e.key === "F10");
}

function Shortcut({ keys }: { keys?: readonly string[] }) {
  if (!keys?.length) return null;
  return (
    <ContextMenuShortcut aria-hidden="true">
      {keys.map((k) => (
        <Kbd key={k}>{k}</Kbd>
      ))}
    </ContextMenuShortcut>
  );
}

function Row({ item }: { item: MenuAction }) {
  const Icon = item.icon;
  const icon = Icon ? <Icon strokeWidth={1.75} aria-hidden="true" /> : null;
  if (item.choices) {
    const { choices } = item;
    return (
      <ContextMenuSub>
        <ContextMenuSubTrigger disabled={item.disabled} label={item.label}>
          {icon}
          <span className="truncate">{item.label}</span>
        </ContextMenuSubTrigger>
        <ContextMenuSubContent>
          <ContextMenuRadioGroup
            value={choices.value}
            onValueChange={(v) => choices.onChoose(String(v))}
          >
            {choices.options.map((o) => (
              <ContextMenuRadioItem key={o.value} value={o.value} label={o.label}>
                {o.label}
              </ContextMenuRadioItem>
            ))}
          </ContextMenuRadioGroup>
        </ContextMenuSubContent>
      </ContextMenuSub>
    );
  }
  if (item.children) {
    return (
      <ContextMenuSub>
        <ContextMenuSubTrigger disabled={item.disabled} label={item.label}>
          {icon}
          <span className="truncate">{item.label}</span>
        </ContextMenuSubTrigger>
        <ContextMenuSubContent>
          <MenuRows items={item.children} />
        </ContextMenuSubContent>
      </ContextMenuSub>
    );
  }
  if (item.checked !== undefined) {
    return (
      <ContextMenuCheckboxItem
        checked={item.checked}
        disabled={item.disabled}
        label={item.label}
        onCheckedChange={() => item.onSelect?.()}
      >
        {icon}
        <span className="truncate">{item.label}</span>
        <Shortcut keys={item.keys} />
      </ContextMenuCheckboxItem>
    );
  }
  return (
    <ContextMenuItem
      variant={item.destructive ? "destructive" : "default"}
      disabled={item.disabled}
      label={item.label}
      onClick={() => item.onSelect?.()}
    >
      {icon}
      <span className="truncate">{item.label}</span>
      <Shortcut keys={item.keys} />
    </ContextMenuItem>
  );
}

function MenuRows({ items }: { items: readonly MenuAction[] }) {
  const sections = arrangeMenu(items);
  return sections.map((s, i) => (
    <Fragment key={s.key}>
      {i > 0 && <ContextMenuSeparator />}
      <ContextMenuGroup>
        {s.items.map((item) => (
          <Row key={item.id} item={item} />
        ))}
      </ContextMenuGroup>
    </Fragment>
  ));
}

interface ScopedContextMenuProps {
  /** What a right-click (or the Menu key) on `target` offers; null opens nothing. */
  resolve: (target: Element, clientX: number) => MenuSpec | null;
  children: ReactNode;
  className?: string;
  /** Tells tests and styles which part of the app this menu belongs to. */
  scope: string;
  /** Makes the region a key scope (`data-key-scope`) whose own keys `onKeyDown` handles. */
  keyScope?: string;
  onKeyDown?: (e: KeyboardEvent<HTMLElement>) => void;
}

/** Opens the menu of the focused element from the keyboard, as a right-click on it would. */
function openFromKeyboard(e: KeyboardEvent<HTMLElement>) {
  if (!isMenuKey(e) || isTyping(e.target)) return;
  const el = e.target as HTMLElement;
  e.preventDefault();
  const r = el.getBoundingClientRect();
  el.dispatchEvent(
    new window.MouseEvent("contextmenu", {
      bubbles: true,
      cancelable: true,
      button: 2,
      clientX: Math.round(r.left + Math.min(r.width / 2, 24)),
      clientY: Math.round(r.top + Math.min(r.height, 28)),
    }),
  );
}

/**
 * A region whose right-click menu depends on what was right-clicked. One menu serves the
 * whole region (a grid of cards, a timeline of blocks), so a thousand cards don't mount a
 * thousand menus. Text fields keep the browser's own menu. Focus goes back to the thing
 * that was right-clicked when the menu closes.
 */
export function ScopedContextMenu({
  resolve,
  children,
  className,
  scope,
  keyScope,
  onKeyDown,
}: ScopedContextMenuProps) {
  const regionRef = useRef<HTMLDivElement>(null);
  const returnRef = useRef<HTMLElement | null>(null);
  const [spec, setSpec] = useState<MenuSpec | null>(null);
  const [open, setOpen] = useState(false);

  const onContextMenuCapture = (e: MouseEvent<HTMLDivElement>) => {
    const target = e.target as Element;
    if (isTyping(target)) {
      e.stopPropagation();
      return;
    }
    const next = resolve(target, e.clientX);
    returnRef.current = focusTargetOf(target, regionRef.current);
    setSpec(hasActions(next) ? next : null);
  };

  return (
    <ContextMenu open={open && spec !== null} onOpenChange={(next) => setOpen(next)}>
      <ContextMenuTrigger
        ref={regionRef}
        className={className}
        data-menu-scope={scope}
        data-key-scope={keyScope}
        onContextMenuCapture={onContextMenuCapture}
        onKeyDown={(e) => {
          if (open) return;
          openFromKeyboard(e);
          if (!e.defaultPrevented) onKeyDown?.(e);
        }}
      >
        {children}
      </ContextMenuTrigger>
      {spec && (
        <ContextMenuContent
          data-menu-for={scope}
          finalFocus={() => {
            const el = returnRef.current;
            return el?.isConnected ? el : (regionRef.current ?? true);
          }}
        >
          {spec.title && (
            <ContextMenuGroup>
              <ContextMenuLabel>{spec.title}</ContextMenuLabel>
            </ContextMenuGroup>
          )}
          <MenuRows items={spec.items} />
        </ContextMenuContent>
      )}
    </ContextMenu>
  );
}
