import { useState } from 'react';
import {
  saveStartupTutorialCompleted,
  storedStartupTutorialStep,
  type StartupTutorialStep
} from './startup-tutorial-storage';

/** The first-run feature tile tutorial. */
export function useStartupTutorial() {
  const [step, setStep] = useState<StartupTutorialStep>(storedStartupTutorialStep);
  const [featureExampleActive, setFeatureExampleActive] = useState(false);

  return {
    step,
    featureExampleActive,
    toggleFeatureExample: () => setFeatureExampleActive((active) => !active),
    finish: () => {
      saveStartupTutorialCompleted();
      setStep('done');
    }
  };
}

export type StartupTutorialController = ReturnType<typeof useStartupTutorial>;
