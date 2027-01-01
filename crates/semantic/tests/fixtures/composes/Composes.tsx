import type { HTMLAttributes, PropsWithoutRef, RefAttributes, RefObject } from 'react'

interface DivProps<T> extends HTMLAttributes<HTMLDivElement> {
  value: T
}

export function Direct(props: DivProps<string>) {
  return null
}

interface ButtonBase<T> extends HTMLAttributes<HTMLButtonElement> {
  item: T
}

interface Chain<T> extends ButtonBase<T>, RefAttributes<HTMLButtonElement> {
  value: T
}

export function Chained(props: Chain<number>) {
  return null
}

interface Plain<T> {
  value: T
}

interface Own<T> extends Plain<T> {
  label: string
}

export function Bare(props: Own<string>) {
  return null
}

export function Mixed(props: DivProps<boolean> & { extra?: number }) {
  return null
}

export interface Fixed extends HTMLAttributes<HTMLSpanElement> {
  size?: number
}

export function Plainly(props: Fixed) {
  return null
}

export function Omitting(props: Omit<HTMLAttributes<HTMLDivElement>, 'id' | 'title'> & { size?: number }) {
  return null
}

export function Picking(props: Pick<HTMLAttributes<HTMLDivElement>, 'id'>) {
  return null
}

interface RefDiv extends HTMLAttributes<HTMLDivElement> {
  ref?: RefObject<HTMLDivElement>
}

export function Unreffed(props: PropsWithoutRef<RefDiv> & { size?: number }) {
  return null
}

export function Reffed(props: RefDiv & { size?: number }) {
  return null
}

export function OmittingOne(props: Omit<HTMLAttributes<HTMLDivElement>, 'id'> & { size?: number }) {
  return null
}

interface Styles {
  a?: string
  b?: string
  c?: string
  d?: string
}

export function Nested(props: Omit<Omit<Styles, 'b'>, 'c' | 'a'> & { own?: number }) {
  return null
}

export function Selected(props: Omit<Pick<Styles, 'a' | 'b'>, 'b'> & { own?: number }) {
  return null
}

export function Twice(props: HTMLAttributes<HTMLDivElement> & Omit<HTMLAttributes<HTMLDivElement>, 'id'>) {
  return null
}

interface Other {
  o?: string
}

export function Selecting(props: Omit<Styles, 'b'> & Pick<Styles, 'a'> & Other) {
  return null
}
