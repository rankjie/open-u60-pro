export default defineNuxtPlugin(() => {
  const router = useRouter()
  // Native menu actions use the dashboard's existing route watcher and v-show
  // tabs, preserving the live document and its device snapshot.
  ;(window as any).openu60NavigateToTab = (tab: string) => router.replace({
    path: '/dashboard',
    query: { ...router.currentRoute.value.query, tab },
  })
})
