// The home page shows the short introduction video, which is kept in R2 rather than in Git. The
// query is the start of the file's SHA-256, so a remade video is never served from a stale cache:
// when the video is remade, update both addresses.
export const video = {
  src: 'https://media.pandra.io/out/short.mp4?v=3f0e0c8cf2647c76',
  poster: 'https://media.pandra.io/out/short.jpg?v=b84623f88939817e',
}
