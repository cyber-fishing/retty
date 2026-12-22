import { defineComponent, h } from 'vue'
import { withBase } from 'vitepress'
import DefaultTheme from 'vitepress/theme'
import './custom.css'

const RettyShot = defineComponent({
  name: 'RettyShot',
  props: {
    src: { type: String, default: '' },
    light: { type: String, default: '' },
    dark: { type: String, default: '' },
    alt: { type: String, required: true },
    altDark: { type: String, default: '' },
    caption: { type: String, default: '' },
  },
  setup(props) {
    return () => {
      const children =
        props.light && props.dark
          ? [
              h('img', {
                class: 'retty-shot-light',
                src: withBase(props.light),
                alt: props.alt,
              }),
              h('img', {
                class: 'retty-shot-dark',
                src: withBase(props.dark),
                alt: props.altDark || props.alt,
              }),
            ]
          : [
              h('img', {
                src: withBase(props.src || props.light),
                alt: props.alt,
              }),
            ]

      if (props.caption) {
        children.push(h('figcaption', { class: 'retty-shot-caption' }, props.caption))
      }

      return h('figure', { class: 'retty-shot' }, children)
    }
  },
})

export default {
  extends: DefaultTheme,
  enhanceApp({ app }: { app: { component: (name: string, comp: unknown) => void } }) {
    app.component('RettyShot', RettyShot)
  },
}
