import type * as React from "react";
import { Nowhere } from "./nowhere";

interface ButtonProps {
  kind: "button";
  /** The text. */
  label: string;
  onPress?: () => void;
}

interface LinkProps {
  kind: "link";
  label: string;
  href: string;
}

/** A union of two props interfaces: every prop of either, optional unless both require it. */
export function Action(props: ButtonProps | LinkProps) {
  return null;
}

/** A union with a member that has no props, which says nothing about which props are required. */
export function Maybe(props: LinkProps | undefined) {
  return null;
}

/** Its props are a type parameter with a constraint and no default: `<Toned />` instantiates it at the constraint. */
export function Toned<P extends { tone: "quiet" | "loud"; dense?: boolean }>(props: P) {
  return null;
}

/** An unconstrained type parameter: `<Open />` instantiates it at `unknown`. */
export function Open<P>(props: P) {
  return null;
}

/** Props that are `any` once the checker reads them: those of a component typed `FC<any>`. */
export function Anything(props: React.ComponentProps<React.FC<any>>) {
  return null;
}

/** Props that are `unknown` once the checker reads them. */
export function Unknowing(props: React.ComponentProps<React.FC<unknown>>) {
  return null;
}

/** Props whose type names a component that does not resolve. */
export function Unresolved(props: React.ComponentProps<typeof Nowhere>) {
  return null;
}

/** A union with a primitive member, whose properties (`length`, `charAt`) are no props. */
export function Labelled(props: LinkProps | string) {
  return null;
}

/** Generic, with props that are not the type parameter itself: they stay open. */
export function Picker<T extends { id: string }>(props: { items: T[] }) {
  return null;
}

/** A union with an empty object member: it has no props, so it says nothing about which are required. */
export function Bare(props: LinkProps | {}) {
  return null;
}

interface LooseProps {
  id: string;
  size?: number;
}

interface TightProps {
  id: string;
  size: number;
}

/** A prop one member requires and another leaves optional is optional. */
export function Sized(props: LooseProps | TightProps) {
  return null;
}

interface SpanProps extends React.HTMLAttributes<HTMLSpanElement> {
  span: string;
}

interface DivProps extends React.HTMLAttributes<HTMLDivElement>, React.RefAttributes<HTMLDivElement> {
  div: string;
}

/** A union whose members extend `@types/react` interfaces composes each of them once. */
export function Tagged(props: SpanProps | DivProps) {
  return null;
}
