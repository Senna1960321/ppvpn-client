# The 24 h memory curve (Linux)

Acceptance 3 of #387, on a dedicated Linux test host. The run uses
Xvfb with Mesa's llvmpipe, so only the slope counts, not the absolute level.
It pushes the same synthetic traffic samples, one per second, as the 2 h
curve in CI. It sends nothing over the network.

## Steps

1. Take the Linux bundle from a CI run: the `flutter-bundle-linux` artifact,
   built by ci.yml's flutter job. Unpack it as `bundle/` next to these
   files. Nothing is compiled on the test host.
2. Build the image (optional `MIRROR` points apt at a local package mirror):
   ```
   docker build -t core-flutter-curve:1 .
   ```
3. Run the curve. It needs no network. Pin the container to dedicated CPU
   cores; `/out` keeps the samples across runs.
   ```
   mkdir -p "$HOME/flutter-curve-out" && docker run --rm --network none \
     --cpuset-cpus="<cpus>" --memory 3g -v "$PWD/bundle:/app/bundle:ro" \
     -v "$HOME/flutter-curve-out:/out" core-flutter-curve:1
   ```
   Stream or copy `curve.csv` off the host periodically while the run is in
   progress so samples are preserved across interruptions.
4. After an interruption, run step 3 again. A new segment continues from the
   total already in `curve.csv`. If the host lost its disk, upload the last
   copy of `curve.csv` to `flutter-curve-out/` first. Report each segment's
   slope on its own, since a restarted app starts its memory from scratch.
