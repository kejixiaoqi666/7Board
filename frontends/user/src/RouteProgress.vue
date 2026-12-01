<script setup lang="ts">
import { onBeforeUnmount, watch } from 'vue'
import { useLoadingBar } from 'naive-ui'

const props = defineProps<{ hash: string }>()
const loadingBar = useLoadingBar()
let timer: ReturnType<typeof setTimeout> | undefined

function startNav() {
  if (timer !== undefined) clearTimeout(timer)
  loadingBar.start()
  timer = setTimeout(() => { timer = undefined; loadingBar.finish() }, 200)
}

watch(() => props.hash, startNav, { immediate: true })

onBeforeUnmount(() => {
  if (timer !== undefined) clearTimeout(timer)
  loadingBar.finish()
})
</script>

<template></template>