<template>
  <!-- brand icon on every slide but the title (which shows the full logo) -->
  <img
    v-if="$nav.currentPage !== 1"
    src="/icon.svg"
    alt=""
    class="absolute bottom-3 right-4 w-9 h-9 opacity-90"
  />
</template>
