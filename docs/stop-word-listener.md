# A listener for stop words

A design for later, not built. For whoever picks up hearing the user over Jarvis on Android's
**All on Bluetooth**. What mobimux does today is in [SPEC.md](../SPEC.md) and
[DESIGN.md](../DESIGN.md) (Jarvis, `EchoRemover`).

## The problem

A lone **stop** said over Jarvis is missed more often than not. **\<wake phrase\>, stop** is not.
The words come from the same speech recognition that takes dictation, which is built to write fluent
sentences: a short word in the middle of someone else's sentence is dropped as noise.

One person's six attempts, recorded over a Bluetooth speaker, then laid one at a time over the
echo of Jarvis's voice, which the echo remover had already learned:

| | **stop** | **\<wake phrase\>, stop** |
|---|---|---|
| Alone, without Jarvis | 3 of 3 | 3 of 3 |
| Over Jarvis, microphone amplified 4 times | 3 of 24 | 24 of 24 |
| Over Jarvis, not amplified (what mobimux does) | 8 of 24 | 24 of 24 |
| The same, Jarvis lowered to a fifth | 10 of 24 | not measured |

Starting recognition afresh every second or so did not help in a partial run. It is one voice, one
room and one speaker: enough to choose a direction, not to promise a rate.

## The design

1. **A keyword spotter beside speech recognition**, only while Jarvis is heard. It answers one
   question: was that a stop word or the wake phrase? The voice daemon's speech library,
   sherpa-onnx, has one (`KeywordSpotter`) that takes the phrases as text, so the wake phrase stays
   the user's choice and nothing is trained. It needs a small model of its own
   ([keyword spotting in sherpa-onnx](https://k2-fsa.github.io/sherpa/onnx/kws/index.html)).
2. **It hears both sounds**: the microphone's own and the one with the echo taken out. Either can
   stop Jarvis, so hearing the user never depends on the echo remover. The page has to send both
   during playback, which doubles 32 kB/s.
3. **It hears Jarvis too.** The same spotter runs on Jarvis's own speech before it is played. A
   word found there, one speaker lag before it is found in the microphone, is his. This replaces
   guessing from the text (`match_over_speech`), and holds for a wake phrase in his own reply.
4. **Speech recognition stays** for the request that follows a wake phrase, and for everything said
   while Jarvis is silent.

## To settle first

- Whether the spotter hears a lone **stop** over real echo. Try this before any of the rest: feed it
  the recordings, with and without the echo taken out.
- The boost and threshold for each phrase. Short words need a lower threshold and so give more
  false alarms.
- Wake phrases typed by the user must turn into the model's tokens; decide what the settings say
  when one does not.
- The model's licence, size, and cost per second of sound, with two or three streams at once.
- On Apple Silicon the daemon runs other engines; check that sherpa-onnx is there as well.

## Done when

On real recordings, from more than one speaker and distance:

- a lone **stop** at a normal volume is caught at least 9 times in 10, within half a second of the
  word's end;
- ten minutes of Jarvis talking alone, saying stop words himself too, never stops him;
- **\<wake phrase\>, stop** is caught as often as without it.

Simulated rooms are no evidence here: they twice predicted success where a real speaker failed.
