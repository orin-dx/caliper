// construct: a union props type, Props = ButtonProps | LinkProps; p in both, optional in one
interface ButtonProps {
  p: 'button'
  onPress?: () => void
}

interface LinkProps {
  p?: 'link'
  href: string
}

type Props = ButtonProps | LinkProps

export function Row(props: Props) {
  return null
}
