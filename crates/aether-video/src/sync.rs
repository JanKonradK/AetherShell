//! A/V sync (W1A): present when `pts <= clock + half a frame`, drop late frames, seek to the next
//! keyframe when more than 250 ms behind.
