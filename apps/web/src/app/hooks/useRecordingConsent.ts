import {
  addParticipant as addDeclaredParticipant,
  confirmParticipant as confirmDeclaredParticipant,
  type DeclaredParticipant,
  type ParticipantsDeclaration,
  removeParticipant as removeDeclaredParticipant,
} from "@stutter-tracker/shared";
import { useEffect, useRef, useState } from "react";
import { loadSoloSpeakerDeclaration, saveSoloSpeakerDeclaration } from "../../storage/localStorage";
import type { useWorkspace } from "./useWorkspace";

type RecordingConsentDeps = Pick<ReturnType<typeof useWorkspace>, "isRecording">;

/** Who is being recorded: the solo declaration and each other person's confirmation (#66, #151). */
export function useRecordingConsent({ isRecording }: RecordingConsentDeps) {
  const [soloSpeaker, setSoloSpeakerState] = useState(loadSoloSpeakerDeclaration);
  // Read when the microphone is acquired, so a change while Record is pending still applies.
  const soloSpeakerRef = useRef(soloSpeaker);
  const setSoloSpeaker = (declared: boolean) => {
    soloSpeakerRef.current = declared;
    setSoloSpeakerState(declared);
    saveSoloSpeakerDeclaration(declared);
    if (declared) setOthersRecorded(false);
  };
  // Recording other people needs each listed person confirmed for this session. Nothing is
  // stored: the list is cleared whenever a recording ends, so it never carries over.
  const [declaration, setDeclarationState] = useState<ParticipantsDeclaration>({
    othersRecorded: false,
    participants: [],
  });
  // Read again when the microphone is acquired, like the solo declaration.
  const participantsRef = useRef(declaration);
  const declare = (next: Partial<ParticipantsDeclaration>) => {
    participantsRef.current = { ...participantsRef.current, ...next };
    setDeclarationState(participantsRef.current);
  };
  const updateParticipants = (
    update: (current: readonly DeclaredParticipant[]) => DeclaredParticipant[],
  ) => declare({ participants: update(participantsRef.current.participants) });
  const setOthersRecorded = (declared: boolean) => {
    declare({ othersRecorded: declared, participants: [] });
    if (declared) setSoloSpeaker(false);
  };
  useEffect(() => {
    if (!isRecording) declare({ participants: [] });
  }, [isRecording]);

  return {
    soloSpeaker,
    soloSpeakerRef,
    setSoloSpeaker,
    othersRecorded: declaration.othersRecorded,
    setOthersRecorded,
    participants: declaration.participants,
    participantsRef,
    addParticipant: (label: string) =>
      updateParticipants((current) => addDeclaredParticipant(current, label, crypto.randomUUID())),
    confirmParticipant: (id: string, confirmed: boolean) =>
      updateParticipants((current) => confirmDeclaredParticipant(current, id, confirmed)),
    removeParticipant: (id: string) =>
      updateParticipants((current) => removeDeclaredParticipant(current, id)),
  };
}
